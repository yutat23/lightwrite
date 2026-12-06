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

    var bom: [UInt8] {
        switch self {
        case .utf8: return [0xEF, 0xBB, 0xBF]
        case .utf16LE: return [0xFF, 0xFE]
        case .utf16BE: return [0xFE, 0xFF]
        default: return []
        }
    }

    public var supportsBOM: Bool { !bom.isEmpty }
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
