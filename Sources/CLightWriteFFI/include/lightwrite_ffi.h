// C ABI of the Rust core (ffi/src/lib.rs). Keep in sync with that file.
#ifndef LIGHTWRITE_FFI_H
#define LIGHTWRITE_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef int32_t LWStatus;
enum {
    LW_STATUS_OK = 0,
    LW_STATUS_IO = 1,
    LW_STATUS_UNSUPPORTED_ENCODING = 2,
    LW_STATUS_MODIFIED_DURING_LOAD = 3,
    LW_STATUS_INVALID_ARGUMENT = 4,
    LW_STATUS_PANIC = 99,
};

/// Loaded document text (opaque).
typedef struct LWDocument LWDocument;

/// Facts about a loaded file. Codes follow the order of the Swift TextEncoding / LineEnding cases.
typedef struct LWLoadInfo {
    uint8_t encoding;       // 0 UTF-8, 1 UTF-16 LE, 2 UTF-16 BE, 3 Shift_JIS, 4 EUC-JP, 5 ISO-2022-JP, 6 Windows-1252
    bool has_bom;
    uint8_t line_ending;    // 0 LF, 1 CRLF, 2 CR
    bool mixed_line_endings;
    uint64_t invalid_sequences;
} LWLoadInfo;

/// Receives a borrowed byte view, valid only during the call.
typedef void (*LWBytesCallback)(void *ctx, const uint8_t *bytes, size_t len);

/// Message of the last failed call on this thread (UTF-8), or NULL.
const char *lw_last_error_message(void);

/// Loads a file; `path` is UTF-8 of `path_len` bytes (no NUL needed). Free with lw_document_free.
LWStatus lw_document_load_file(const uint8_t *path, size_t path_len, LWDocument **out);
void lw_document_free(LWDocument *doc);

LWLoadInfo lw_document_info(const LWDocument *doc);
/// Length in bytes (UTF-8, newlines normalized to LF, BOM excluded).
size_t lw_document_length(const LWDocument *doc);
size_t lw_document_line_count(const LWDocument *doc);
/// Calls `cb` once with the bytes of 0-based `line` (without its LF).
LWStatus lw_document_with_line(const LWDocument *doc, size_t line, void *ctx, LWBytesCallback cb);

#ifdef __cplusplus
}
#endif

#endif
