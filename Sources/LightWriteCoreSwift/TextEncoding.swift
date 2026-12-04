import Foundation

public enum TextEncoding: String, Codable, CaseIterable, Sendable {
    case utf8, utf16LE, utf16BE, shiftJIS, eucJP, iso2022JP, windows1252

    public var displayName: String {
        switch self {
        case .utf8: return "UTF-8"
        case .utf16LE: return "UTF-16 LE"
        case .utf16BE: return "UTF-16 BE"
        case .shiftJIS: return "Shift_JIS"
        case .eucJP: return "EUC-JP"
        case .iso2022JP: return "JIS (ISO-2022-JP)"
        case .windows1252: return "Western (Windows-1252)"
        }
    }

    var iconvName: String {
        switch self {
        case .utf8: return "UTF-8"
        case .utf16LE: return "UTF-16LE"
        case .utf16BE: return "UTF-16BE"
        case .shiftJIS: return "CP932"
        case .eucJP: return "EUC-JP-MS"
        case .iso2022JP: return "ISO-2022-JP"
        case .windows1252: return "CP1252"
        }
    }

    var bom: [UInt8] {
        switch self {
        case .utf8: return [0xEF, 0xBB, 0xBF]
        case .utf16LE: return [0xFF, 0xFE]
        case .utf16BE: return [0xFE, 0xFF]
        default: return []
        }
    }

    public var supportsBOM: Bool { !bom.isEmpty }
    var unitSize: Int { self == .utf16LE || self == .utf16BE ? 2 : 1 }
}

public enum LineEnding: String, Codable, CaseIterable, Sendable {
    case lf, crlf, cr

    public var displayName: String {
        switch self {
        case .lf: return "LF"
        case .crlf: return "CRLF"
        case .cr: return "CR"
        }
    }

    var bytes: [UInt8] {
        switch self {
        case .lf: return [10]
        case .crlf: return [13, 10]
        case .cr: return [13]
        }
    }
}

public enum EncodingDetector {
    /// Detects encoding and BOM from the head of a file.
    public static func detect(_ p: UnsafePointer<UInt8>, _ n: Int) -> (TextEncoding, bom: Bool) {
        if n >= 3 && p[0] == 0xEF && p[1] == 0xBB && p[2] == 0xBF { return (.utf8, true) }
        if n >= 2 && p[0] == 0xFF && p[1] == 0xFE { return (.utf16LE, true) }
        if n >= 2 && p[0] == 0xFE && p[1] == 0xFF { return (.utf16BE, true) }
        if n == 0 { return (.utf8, false) }

        // UTF-16 without BOM: many NULs on one parity.
        var evenNul = 0, oddNul = 0
        let m = min(n, 64 * 1024)
        for i in 0..<m where p[i] == 0 { if i & 1 == 0 { evenNul += 1 } else { oddNul += 1 } }
        if evenNul + oddNul > m / 8 {
            if oddNul > evenNul * 4 { return (.utf16LE, false) }
            if evenNul > oddNul * 4 { return (.utf16BE, false) }
        }

        var hasHigh = false
        var hasEsc = false
        for i in 0..<n {
            if p[i] >= 0x80 { hasHigh = true; break }
            if p[i] == 0x1B && i + 2 < n && p[i + 1] == 0x24 && (p[i + 2] == 0x42 || p[i + 2] == 0x40) { hasEsc = true }
        }
        if !hasHigh && hasEsc { return (.iso2022JP, false) }

        if TextScan.isValidUTF8Sample(p, n) { return (.utf8, false) }

        let sjis = sjisScore(p, n)
        let euc = eucScore(p, n)
        if sjis.errors == 0 && euc.errors == 0 { return (euc.chars > sjis.chars ? .eucJP : .shiftJIS, false) }
        if sjis.errors <= euc.errors && sjis.errors * 50 < max(sjis.chars, 1) { return (.shiftJIS, false) }
        if euc.errors < sjis.errors && euc.errors * 50 < max(euc.chars, 1) { return (.eucJP, false) }
        return (sjis.errors <= euc.errors ? .shiftJIS : .windows1252, false)
    }

    /// Counts well-formed double-byte characters and errors when parsed as CP932.
    static func sjisScore(_ p: UnsafePointer<UInt8>, _ n: Int) -> (chars: Int, errors: Int) {
        var i = 0, chars = 0, errors = 0
        while i < n {
            let b = p[i]
            if b < 0x80 || (b >= 0xA1 && b <= 0xDF) { i += 1; continue }
            if (b >= 0x81 && b <= 0x9F) || (b >= 0xE0 && b <= 0xFC) {
                if i + 1 >= n { break }
                let t = p[i + 1]
                if (t >= 0x40 && t <= 0x7E) || (t >= 0x80 && t <= 0xFC) { chars += 1; i += 2; continue }
            }
            errors += 1
            i += 1
        }
        return (chars, errors)
    }

    static func eucScore(_ p: UnsafePointer<UInt8>, _ n: Int) -> (chars: Int, errors: Int) {
        var i = 0, chars = 0, errors = 0
        while i < n {
            let b = p[i]
            if b < 0x80 { i += 1; continue }
            if b == 0x8E {  // half-width katakana
                if i + 1 >= n { break }
                if p[i + 1] >= 0xA1 && p[i + 1] <= 0xDF { chars += 1; i += 2; continue }
            } else if b == 0x8F {  // JIS X 0212
                if i + 2 >= n { break }
                if p[i + 1] >= 0xA1 && p[i + 1] <= 0xFE && p[i + 2] >= 0xA1 && p[i + 2] <= 0xFE { chars += 1; i += 3; continue }
            } else if b >= 0xA1 && b <= 0xFE {
                if i + 1 >= n { break }
                if p[i + 1] >= 0xA1 && p[i + 1] <= 0xFE { chars += 1; i += 2; continue }
            }
            errors += 1
            i += 1
        }
        return (chars, errors)
    }
}

/// Streaming iconv wrapper.
final class IconvConverter {
    private let cd: iconv_t
    /// Number of input bytes (or code units) that could not be converted.
    private(set) var errors = 0
    private var pending: [UInt8] = []
    private let replacement: [UInt8]
    private let skipUnit: Int

    init?(from: String, to: String, replacement: [UInt8], skipUnit: Int) {
        guard let cd = iconv_open(to, from), cd != iconv_t(bitPattern: -1) else { return nil }
        self.cd = cd
        self.replacement = replacement
        self.skipUnit = skipUnit
    }

    deinit { iconv_close(cd) }

    /// Converts `input` (plus any carried-over incomplete sequence), appending to `out`.
    func convert(_ input: UnsafeBufferPointer<UInt8>, final: Bool, into out: (UnsafeBufferPointer<UInt8>) -> Void) {
        var data = pending
        data.append(contentsOf: input)
        pending.removeAll()
        let outCap = max(data.count * 4, 64)
        let outBuf = UnsafeMutablePointer<UInt8>.allocate(capacity: outCap)
        defer { outBuf.deallocate() }
        data.withUnsafeMutableBufferPointer { inBuf in
            var inPtr: UnsafeMutablePointer<CChar>? = UnsafeMutableRawPointer(inBuf.baseAddress)?.assumingMemoryBound(to: CChar.self)
            var inLeft = inBuf.count
            while inLeft > 0 {
                var outPtr: UnsafeMutablePointer<CChar>? = UnsafeMutableRawPointer(outBuf).assumingMemoryBound(to: CChar.self)
                var outLeft = outCap
                let r = iconv(cd, &inPtr, &inLeft, &outPtr, &outLeft)
                let produced = outCap - outLeft
                if produced > 0 { out(UnsafeBufferPointer(start: outBuf, count: produced)) }
                if r != -1 { break }
                switch errno {
                case E2BIG:
                    continue
                case EINVAL:
                    // Incomplete sequence at the end of the chunk.
                    if final {
                        errors += 1
                        replacement.withUnsafeBufferPointer { out($0) }
                        inLeft = 0
                    } else {
                        let start = inBuf.count - inLeft
                        pending = Array(inBuf[start...])
                        inLeft = 0
                    }
                default:
                    // Invalid or unconvertible sequence: emit replacement and skip one unit.
                    errors += 1
                    replacement.withUnsafeBufferPointer { out($0) }
                    var unit = skipUnit
                    if unit == 0, let b = inPtr.map({ UInt8(bitPattern: $0[0]) }) {
                        unit = b < 0xC0 ? 1 : b < 0xE0 ? 2 : b < 0xF0 ? 3 : 4  // one UTF-8 character
                    }
                    let skip = min(max(unit, 1), inLeft)
                    inPtr = inPtr.map { $0 + skip }
                    inLeft -= skip
                }
            }
        }
        if final {
            var outPtr: UnsafeMutablePointer<CChar>? = UnsafeMutableRawPointer(outBuf).assumingMemoryBound(to: CChar.self)
            var outLeft = outCap
            _ = iconv(cd, nil, nil, &outPtr, &outLeft)  // flush shift state (ISO-2022-JP)
            let produced = outCap - outLeft
            if produced > 0 { out(UnsafeBufferPointer(start: outBuf, count: produced)) }
        }
    }
}
