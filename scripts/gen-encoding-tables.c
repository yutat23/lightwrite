// Generates the conversion tables of the Rust core (core/data/*.bin) from the system iconv,
// so the Rust core converts exactly like the Swift app (which calls iconv) on the same macOS.
//
//   cc -O2 -o /tmp/gen scripts/gen-encoding-tables.c -liconv && /tmp/gen core/data
//
// Decode tables (*.dec) are tries of 256-entry nodes of little-endian u32, node 0 first:
//   0x00000000..0x0010FFFF  the byte sequence so far decodes to this scalar
//   0x80000000 | n          incomplete: continue in node n with the next byte
//   0xFFFFFFFF              invalid (iconv: EILSEQ at the first byte)
//   0xFFFFFFFE              consumed without output
//   Identical leaf nodes are shared.
// Encode tables (*.enc), all little-endian u32 unless noted:
//   count, then `count` pairs sorted by scalar: scalar, (length << 24) | offset into the bytes,
//   then the bytes (u8). Some scalars encode to several characters (iconv's fallbacks, e.g. U+FB01 -> "fi").
// ISO-2022-JP is stateful; its tables cover one character set each (see core/src/encoding.rs).
#include <errno.h>
#include <iconv.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define INVALID 0xFFFFFFFFu
#define EMPTY 0xFFFFFFFEu
#define MORE 0x80000000u

static const char *outdir;

enum { R_OK, R_ILSEQ, R_INVAL };

// Converts `in` from a fresh state; returns the status and fills `out`/`outlen`.
static int conv(iconv_t cd, const uint8_t *in, size_t n, uint8_t *out, size_t *outlen) {
    iconv(cd, NULL, NULL, NULL, NULL);
    char *ip = (char *)in, *op = (char *)out;
    size_t il = n, ol = 64;
    size_t r = iconv(cd, &ip, &il, &op, &ol);
    *outlen = 64 - ol;
    if (r == (size_t)-1) return errno == EINVAL ? R_INVAL : R_ILSEQ;
    char *op2 = op;
    iconv(cd, NULL, NULL, &op2, &ol);
    *outlen = (size_t)(op2 - (char *)out);
    return R_OK;
}

// Decodes UTF-8 `s` of `n` bytes into one scalar; returns -1 unless it is exactly one.
static long one_scalar(const uint8_t *s, size_t n) {
    if (n == 0) return -1;
    uint32_t c;
    size_t len;
    if (s[0] < 0x80) { c = s[0]; len = 1; }
    else if (s[0] < 0xE0) { c = s[0] & 0x1F; len = 2; }
    else if (s[0] < 0xF0) { c = s[0] & 0x0F; len = 3; }
    else { c = s[0] & 0x07; len = 4; }
    if (len != n) return -1;
    for (size_t i = 1; i < n; i++) c = (c << 6) | (s[i] & 0x3F);
    return c;
}

typedef struct { uint32_t *v; size_t nodes, cap; } Trie;

static size_t new_node(Trie *t) {
    if (t->nodes == t->cap) {
        t->cap = t->cap ? t->cap * 2 : 64;
        t->v = realloc(t->v, t->cap * 256 * 4);
    }
    for (int i = 0; i < 256; i++) t->v[t->nodes * 256 + i] = INVALID;
    return t->nodes++;
}

// Fills node `node` for sequences `prefix` + b. `lo`..`hi` limits the bytes probed at every level
// (others stay invalid).
static void explore(Trie *t, iconv_t cd, size_t node, uint8_t *prefix, size_t plen, size_t skip, int lo, int hi, const char *name) {
    for (int b = lo; b <= hi; b++) {
        prefix[plen] = (uint8_t)b;
        uint8_t out[64];
        size_t ol;
        int r = conv(cd, prefix, plen + 1, out, &ol);
        uint32_t v;
        if (r == R_OK) {
            if (ol == 0) v = EMPTY;
            else {
                long c = one_scalar(out, ol);
                if (c < 0) { fprintf(stderr, "%s: sequence decodes to several scalars\n", name); exit(1); }
                v = (uint32_t)c;
            }
        } else if (r == R_ILSEQ) v = INVALID;
        else {
            if (plen + 1 - skip >= 4) { fprintf(stderr, "%s: sequence too long\n", name); exit(1); }
            size_t child = new_node(t);
            explore(t, cd, child, prefix, plen + 1, skip, lo, hi, name);
            if (child == t->nodes - 1) {  // a leaf: share an identical one
                for (size_t k = 0; k < child; k++) {
                    if (memcmp(t->v + k * 256, t->v + child * 256, 1024) == 0) { t->nodes--; child = k; break; }
                }
            }
            v = MORE | (uint32_t)child;
        }
        t->v[node * 256 + b] = v;
    }
}

// Writes to `<outdir>/<file>.tmp` and renames it into place once complete.
static FILE *open_out(const char *file, char *tmp, size_t tmplen) {
    snprintf(tmp, tmplen, "%s/%s.tmp", outdir, file);
    FILE *f = fopen(tmp, "wb");
    if (!f) { perror(tmp); exit(1); }
    return f;
}

static void put(FILE *f, const void *p, size_t n, const char *tmp) {
    if (fwrite(p, 1, n, f) != n) { perror(tmp); exit(1); }
}

static void close_out(FILE *f, const char *file, const char *tmp) {
    char path[1024];
    snprintf(path, sizeof path, "%s/%s", outdir, file);
    if (fclose(f) != 0 || rename(tmp, path) != 0) { perror(path); exit(1); }
}

static void write_file(const char *file, const uint32_t *v, size_t count) {
    char tmp[1024];
    FILE *f = open_out(file, tmp, sizeof tmp);
    for (size_t i = 0; i < count; i++) {
        uint8_t b[4] = {v[i], v[i] >> 8, v[i] >> 16, v[i] >> 24};
        put(f, b, 4, tmp);
    }
    close_out(f, file, tmp);
    printf("%s: %zu bytes\n", file, count * 4);
}

// Decode trie of sequences that start after `escape` (e.g. an ISO-2022 designation).
static void gen_decode(const char *iconv_name, const char *file, const uint8_t *escape, size_t esclen, int lo, int hi) {
    iconv_t cd = iconv_open("UTF-8", iconv_name);
    if (cd == (iconv_t)-1) { perror(iconv_name); exit(1); }
    Trie t = {0};
    uint8_t prefix[16];
    memcpy(prefix, escape, esclen);
    new_node(&t);
    explore(&t, cd, 0, prefix, esclen, esclen, lo, hi, iconv_name);
    write_file(file, t.v, t.nodes * 256);
    iconv_close(cd);
}

static size_t utf8(uint32_t c, uint8_t *s) {
    if (c < 0x80) { s[0] = c; return 1; }
    if (c < 0x800) { s[0] = 0xC0 | c >> 6; s[1] = 0x80 | (c & 0x3F); return 2; }
    if (c < 0x10000) { s[0] = 0xE0 | c >> 12; s[1] = 0x80 | ((c >> 6) & 0x3F); s[2] = 0x80 | (c & 0x3F); return 3; }
    s[0] = 0xF0 | c >> 18; s[1] = 0x80 | ((c >> 12) & 0x3F); s[2] = 0x80 | ((c >> 6) & 0x3F); s[3] = 0x80 | (c & 0x3F);
    return 4;
}

// Encode table. With `escape`, only scalars that encode as `escape` + bytes (+ `trailer`) are kept,
// and the escape/trailer are stripped (ISO-2022-JP character sets). Each scalar is converted on its
// own from the initial state: iconv's output for a character can also depend on the characters
// before it in the same call (it prefers the set used just before, within batches of 32), which
// the Rust core deliberately does not reproduce.
static void gen_encode(const char *iconv_name, const char *file, const uint8_t *escape, size_t esclen,
                       const uint8_t *trailer, size_t trlen) {
    iconv_t cd = iconv_open(iconv_name, "UTF-8");
    if (cd == (iconv_t)-1) { perror(iconv_name); exit(1); }
    uint32_t *v = NULL;
    uint8_t *blob = NULL;
    size_t n = 0, cap = 0, blob_len = 0, blob_cap = 0;
    for (uint32_t c = 0; c <= 0x10FFFF; c++) {
        if (c >= 0xD800 && c <= 0xDFFF) continue;
        uint8_t in[4], out[64];
        size_t il = utf8(c, in), ol;
        if (conv(cd, in, il, out, &ol) != R_OK) continue;
        const uint8_t *body = out;
        size_t blen = ol;
        if (esclen) {
            if (ol < esclen + trlen || memcmp(out, escape, esclen) != 0) continue;
            if (memcmp(out + ol - trlen, trailer, trlen) != 0) continue;
            body = out + esclen;
            blen = ol - esclen - trlen;
        }
        if (blen == 0 || blen > 255) { fprintf(stderr, "%s: U+%04X encodes to %zu bytes\n", iconv_name, c, blen); exit(1); }
        if (n + 2 > cap) { cap = cap ? cap * 2 : 4096; v = realloc(v, cap * 4); }
        if (blob_len + blen > blob_cap) { blob_cap = blob_cap ? blob_cap * 2 : 65536; blob = realloc(blob, blob_cap); }
        v[n++] = c;
        v[n++] = (uint32_t)blen << 24 | (uint32_t)blob_len;
        memcpy(blob + blob_len, body, blen);
        blob_len += blen;
    }
    char tmp[1024];
    FILE *f = open_out(file, tmp, sizeof tmp);
    uint32_t count = (uint32_t)(n / 2);
    uint8_t hdr[4] = {count, count >> 8, count >> 16, count >> 24};
    put(f, hdr, 4, tmp);
    for (size_t i = 0; i < n; i++) {
        uint8_t b[4] = {v[i], v[i] >> 8, v[i] >> 16, v[i] >> 24};
        put(f, b, 4, tmp);
    }
    if (blob_len) put(f, blob, blob_len, tmp);
    close_out(f, file, tmp);
    printf("%s: %u scalars, %zu bytes\n", file, count, 4 + n * 4 + blob_len);
    free(v);
    free(blob);
    iconv_close(cd);
}


int main(int argc, char **argv) {
    if (argc != 2) { fprintf(stderr, "usage: %s <output dir>\n", argv[0]); return 2; }
    outdir = argv[1];
    gen_decode("CP932", "cp932.dec", NULL, 0, 0, 255);
    gen_decode("EUC-JP-MS", "eucjpms.dec", NULL, 0, 0, 255);
    gen_decode("CP1252", "cp1252.dec", NULL, 0, 0, 255);
    gen_encode("CP932", "cp932.enc", NULL, 0, NULL, 0);
    gen_encode("EUC-JP-MS", "eucjpms.enc", NULL, 0, NULL, 0);
    gen_encode("CP1252", "cp1252.enc", NULL, 0, NULL, 0);
    // ISO-2022-JP: graphic bytes after each designation.
    const uint8_t b0208[] = {0x1B, 0x24, 0x42}, a0208[] = {0x1B, 0x24, 0x40}, roman[] = {0x1B, 0x28, 0x4A}, ascii[] = {0x1B, 0x28, 0x42};
    gen_decode("ISO-2022-JP", "iso2022jp-0208.dec", b0208, 3, 0x21, 0x7E);
    gen_decode("ISO-2022-JP", "iso2022jp-0208-1978.dec", a0208, 3, 0x21, 0x7E);
    gen_decode("ISO-2022-JP", "iso2022jp-roman.dec", roman, 3, 0x21, 0x7E);
    gen_encode("ISO-2022-JP", "iso2022jp-0208.enc", b0208, 3, ascii, 3);
    gen_encode("ISO-2022-JP", "iso2022jp-0208-1978.enc", a0208, 3, ascii, 3);
    gen_encode("ISO-2022-JP", "iso2022jp-roman.enc", roman, 3, ascii, 3);
    return 0;
}
