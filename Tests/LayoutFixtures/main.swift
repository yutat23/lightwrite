import Foundation
import LightWriteCoreSwift

/// Deterministic SplitMix64 PRNG for reproducible layout parity fixtures.
struct SplitMix64 {
    var state: UInt64

    init(seed: UInt64) {
        self.state = seed
    }

    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }

    mutating func range(_ upper: Int) -> Int {
        guard upper > 0 else { return 0 }
        return Int(next() % UInt64(upper))
    }
}

let cellsPerHalf = 6

/// Non-core scalar overrides for `full_width_grid` mode (values strictly 6 or 12).
let fullWidthOverrides: [(UInt32, Int)] = [
    (0x00E9, 6),   // é
    (0x03B1, 6),   // α
    (0x03B2, 12),  // β
    (0x2014, 12),  // —
    (0x203B, 12),  // ※
    (0x2192, 12),  // →
    (0x2605, 12),  // ★
    (0xFF76, 6),   // ｶ
    (0xFF85, 6),   // ﾅ
    (0xFFFD, 12),  // replacement character (invalid UTF-8)
]

/// Non-core scalar overrides for `natural_grid` mode (values in 3...12).
let naturalOverrides: [(UInt32, Int)] = [
    (0x00E9, 6),    // é
    (0x03B1, 5),    // α
    (0x03B2, 8),    // β
    (0x2014, 12),   // —
    (0x203B, 10),   // ※
    (0x2192, 9),    // →
    (0x2605, 9),    // ★
    (0x3000, 10),   // fullwidth space
    (0x3001, 11),   // 、
    (0x3002, 11),   // 。
    (0x3042, 11),   // あ
    (0x3044, 11),   // い
    (0x3046, 11),   // う
    (0x304B, 11),   // か
    (0x5B57, 12),   // 字
    (0x6F22, 12),   // 漢
    (0xFF0C, 11),   // ，
    (0xFF0E, 11),   // ．
    (0xFF76, 6),    // ｶ
    (0xFF85, 6),    // ﾅ
    (0xFFFD, 7),    // replacement character (invalid UTF-8)
    (0x1F44D, 12),  // 👍
    (0x1F467, 12),  // 👧
    (0x1F468, 12),  // 👨
    (0x1F469, 12),  // 👩
    (0x1F4BB, 12),  // 💻
    (0x1F600, 12),  // 😀
]

let fullWidthMap = Dictionary(uniqueKeysWithValues: fullWidthOverrides)
let naturalMap = Dictionary(uniqueKeysWithValues: naturalOverrides)

enum WidthMode: String {
    case charWidth = "char_width"
    case fullWidthGrid = "full_width_grid"
    case naturalGrid = "natural_grid"

    var asciiWidth: Int {
        switch self {
        case .charWidth: return 1
        case .fullWidthGrid, .naturalGrid: return cellsPerHalf
        }
    }

    /// Width function matching Swift `CharWidth.cells` and `EditorLayout.CellWidthTable` rules.
    var function: CellWidthFunction {
        switch self {
        case .charWidth:
            return CharWidth.cells
        case .fullWidthGrid:
            return { v in
                if v < 0xA0 || (v >= 0xD800 && v <= 0xDFFF) || v >= 0x11_0000 {
                    return cellsPerHalf
                }
                if CharWidth.isZeroWidth(v) { return 0 }
                if CharWidth.isWide(v) { return cellsPerHalf * 2 }
                return fullWidthMap[v] ?? cellsPerHalf
            }
        case .naturalGrid:
            return { v in
                if v < 0xA0 || (v >= 0xD800 && v <= 0xDFFF) || v >= 0x11_0000 {
                    return cellsPerHalf
                }
                if CharWidth.isZeroWidth(v) { return 0 }
                if let w = naturalMap[v] { return w }
                return CharWidth.isWide(v) ? cellsPerHalf * 2 : cellsPerHalf
            }
        }
    }
}

func hexEncode(_ bytes: [UInt8]) -> String {
    let digits = Array("0123456789abcdef".utf8)
    var out = [UInt8]()
    out.reserveCapacity(bytes.count * 2)
    for b in bytes {
        out.append(digits[Int(b >> 4)])
        out.append(digits[Int(b & 0x0F)])
    }
    return String(decoding: out, as: UTF8.self)
}

func previousBoundary(_ bytes: [UInt8], _ i: Int) -> Int {
    var j = i - 1
    while j > 0 && bytes[j] & 0xC0 == 0x80 { j -= 1 }
    return max(0, j)
}

struct CaseSpec {
    let name: String
    let bytes: [UInt8]
    let tabWidth: Int
    let wrapColumns: Int?
    let mode: WidthMode
}

func buildCases() -> [CaseSpec] {
    var cases: [CaseSpec] = []

    // Hand-crafted edge cases.
    cases.append(CaseSpec(name: "edge_empty", bytes: [], tabWidth: 4, wrapColumns: 8, mode: .charWidth))
    cases.append(CaseSpec(
        name: "edge_tabs_ascii_nowrap",
        bytes: Array("\ta\t\tabcdefgh\t".utf8),
        tabWidth: 4,
        wrapColumns: nil,
        mode: .charWidth
    ))
    cases.append(CaseSpec(
        name: "edge_tabs_ascii_wrap",
        bytes: Array("\ta\t\tabcdefgh\t123456789".utf8),
        tabWidth: 4,
        wrapColumns: 10,
        mode: .charWidth
    ))
    cases.append(CaseSpec(
        name: "edge_kinsoku_jp",
        bytes: Array("ああああ。ああああ。。漢字、。，．12345678.".utf8),
        tabWidth: 4,
        wrapColumns: 8,
        mode: .charWidth
    ))
    cases.append(CaseSpec(
        name: "edge_kinsoku_grid",
        bytes: Array("ああああ。ああああ。。12345678.".utf8),
        tabWidth: 4,
        wrapColumns: 8 * cellsPerHalf,
        mode: .fullWidthGrid
    ))
    cases.append(CaseSpec(
        name: "edge_zwj_combining",
        bytes: Array("a\t\tb\t日本語\t👨‍👩‍👧‍👦\te\u{0301}\u{0308}か\u{3099}👍🏽👩‍💻\u{200B}\u{FE0F}".utf8),
        tabWidth: 4,
        wrapColumns: 14,
        mode: .charWidth
    ))
    cases.append(CaseSpec(
        name: "edge_zwj_combining_natural",
        bytes: Array("a\t\tb\tあいう\t👨‍👩‍👧\te\u{0301}\u{0308}か\u{3099}★→—".utf8),
        tabWidth: 4,
        wrapColumns: 14 * cellsPerHalf,
        mode: .naturalGrid
    ))
    // Invalid UTF-8 sequences: lone continuation, overlong, truncated 2/3/4-byte, invalid after ZWJ.
    let invalidBytes: [UInt8] = [
        0x41, 0x80, 0xC0, 0x80, 0xC1, 0xBF, 0xC2, 0xE3, 0x81,
        0xF0, 0x9F, 0x98, 0xFF, 0x09,
        0xE2, 0x80, 0x8D, 0x80, // ZWJ followed by invalid byte
        0xE2, 0x80, 0x41,       // truncated ZWJ followed by 'A'
        0xE3, 0x81, 0x82,       // valid 'あ'
    ]
    cases.append(CaseSpec(name: "edge_invalid_utf8_char", bytes: invalidBytes, tabWidth: 4, wrapColumns: 8, mode: .charWidth))
    cases.append(CaseSpec(name: "edge_invalid_utf8_grid", bytes: invalidBytes, tabWidth: 2, wrapColumns: 10 * cellsPerHalf, mode: .fullWidthGrid))
    cases.append(CaseSpec(name: "edge_invalid_utf8_natural", bytes: invalidBytes, tabWidth: 8, wrapColumns: 12 * cellsPerHalf, mode: .naturalGrid))
    cases.append(CaseSpec(
        name: "edge_long_word_wrap",
        bytes: Array("supercalifragilisticexpialidocious word1234567890 end".utf8),
        tabWidth: 4,
        wrapColumns: 10,
        mode: .charWidth
    ))
    cases.append(CaseSpec(
        name: "edge_symbols_grid_vs_natural",
        bytes: Array("éαβ—※→★ｶﾅあ漢字".utf8),
        tabWidth: 4,
        wrapColumns: 10 * cellsPerHalf,
        mode: .fullWidthGrid
    ))

    // Fixed-seed randomized lines.
    let validAtoms: [[UInt8]] = [
        Array("a".utf8),
        Array("hello".utf8),
        Array("word123".utf8),
        Array(" ".utf8),
        Array("\t".utf8),
        Array("あ".utf8),
        Array("い".utf8),
        Array("う".utf8),
        Array("漢字".utf8),
        Array("、".utf8),
        Array("。".utf8),
        Array("，".utf8),
        Array("．".utf8),
        Array(",".utf8),
        Array(".".utf8),
        Array("é".utf8),
        Array("e\u{0301}".utf8),
        Array("e\u{0301}\u{0308}".utf8),
        Array("か\u{3099}".utf8),
        Array("😀".utf8),
        Array("👍🏽".utf8),
        Array("👨‍👩‍👧".utf8),
        Array("👩‍💻".utf8),
        Array("\u{200B}".utf8),
        Array("\u{FE0F}".utf8),
        Array("　".utf8),
        Array("ｶﾅ".utf8),
        Array("★".utf8),
        Array("α".utf8),
        Array("β".utf8),
        Array("→".utf8),
        Array("—".utf8),
        Array("※".utf8),
    ]
    let invalidAtoms: [[UInt8]] = [
        [0x80],
        [0xC0, 0x80],
        [0xC2],
        [0xE3, 0x81],
        [0xF0, 0x9F, 0x98],
        [0xFF],
    ]

    var rng = SplitMix64(seed: 0x4C57_2EF1_705E_ED01)
    let tabOptions = [1, 2, 4, 8]
    let modeOptions: [WidthMode] = [.charWidth, .fullWidthGrid, .naturalGrid]

    // 30 short/medium random lines.
    for idx in 0..<30 {
        let includeInvalid = (idx % 4 == 3)
        let atomCount = 8 + rng.range(36)
        var bytes: [UInt8] = []
        for _ in 0..<atomCount {
            if includeInvalid && rng.range(10) == 0 {
                bytes.append(contentsOf: invalidAtoms[rng.range(invalidAtoms.count)])
            } else {
                bytes.append(contentsOf: validAtoms[rng.range(validAtoms.count)])
            }
        }
        let mode = modeOptions[idx % modeOptions.count]
        let tabWidth = tabOptions[rng.range(tabOptions.count)]
        let wrapColumns: Int?
        if idx % 5 == 0 {
            wrapColumns = nil
        } else {
            let cols = 8 + rng.range(24)
            wrapColumns = cols * mode.asciiWidth
        }
        cases.append(CaseSpec(
            name: String(format: "rand_%02d", idx),
            bytes: bytes,
            tabWidth: tabWidth,
            wrapColumns: wrapColumns,
            mode: mode
        ))
    }

    // 4 long lines (> 1500 bytes, crossing multiple 1024-byte checkpoints).
    let longConfigs: [(String, WidthMode, Int, Int?)] = [
        ("long_nowrap_char", .charWidth, 4, nil),
        ("long_wrap_char", .charWidth, 4, 24),
        ("long_wrap_grid", .fullWidthGrid, 8, 30 * cellsPerHalf),
        ("long_wrap_natural", .naturalGrid, 2, 20 * cellsPerHalf),
    ]
    for (idx, cfg) in longConfigs.enumerated() {
        var bytes: [UInt8] = []
        let targetBytes = 1700 + idx * 180
        while bytes.count < targetBytes {
            if idx == 3 && rng.range(40) == 0 {
                bytes.append(contentsOf: invalidAtoms[rng.range(invalidAtoms.count)])
            } else {
                bytes.append(contentsOf: validAtoms[rng.range(validAtoms.count)])
            }
        }
        cases.append(CaseSpec(
            name: cfg.0,
            bytes: bytes,
            tabWidth: cfg.2,
            wrapColumns: cfg.3,
            mode: cfg.1
        ))
    }

    return cases
}

func sampleQuarterTargets(totalCells: Int, asciiWidth: Int, rng: inout SplitMix64, count: Int) -> [Int] {
    var nums: [Int] = [-4, 0, 1, 2, 3, 4]
    let maxQ = totalCells * 4
    nums.append(maxQ)
    nums.append(maxQ + 1)
    nums.append(maxQ + 20)
    if maxQ > 0 {
        for _ in 0..<count {
            nums.append(rng.range(maxQ + 4 * asciiWidth))
        }
    }
    return Array(Set(nums)).sorted()
}

func emitCaseJSON(_ spec: CaseSpec, rng: inout SplitMix64) -> String {
    let params = LayoutParams(
        tabWidth: spec.tabWidth,
        wrapColumns: spec.wrapColumns,
        asciiWidth: spec.mode.asciiWidth
    )
    let widthFn = spec.mode.function

    var rowsStr = ""
    var checkpointsStr = ""
    var byteToCell: [Int] = []
    var byteToRow: [Int] = []
    var cellToByte: [(Int, Int)] = []
    var cellAtOrAfter: [(Int, Int, Int)] = []
    var rowCellToByte: [(Int, Int, Int)] = []
    var totalCells = 0

    spec.bytes.withUnsafeBufferPointer { buf in
        let layout = LineLayout(bytes: buf, params: params, width: widthFn)
        let walker = CellWalker(bytes: buf, params: params, width: widthFn)
        totalCells = layout.totalCells

        rowsStr = layout.rows.map { "[\($0.byte),\($0.cell)]" }.joined(separator: ",")
        checkpointsStr = layout.checkpoints.map { "[\($0.byte),\($0.cell)]" }.joined(separator: ",")

        byteToCell.reserveCapacity(spec.bytes.count + 1)
        byteToRow.reserveCapacity(spec.bytes.count + 1)
        for b in 0...spec.bytes.count {
            byteToCell.append(walker.cell(atByte: b, from: layout.mark(beforeByte: b)))
            byteToRow.append(layout.row(forByte: b))
        }

        // Full-line cell -> byte (quarter-cell exact binary floats).
        let qTargets = sampleQuarterTargets(
            totalCells: totalCells,
            asciiWidth: params.asciiWidth,
            rng: &rng,
            count: 14
        )
        for q in qTargets {
            let target = Double(q) / 4.0
            let cFloor = max(0, Int(target))
            let mark = layout.mark(beforeCell: cFloor)
            let b = walker.byte(nearestCell: target, from: mark, limit: spec.bytes.count)
            cellToByte.append((q, b))
        }

        // byte_at_or_after_cell queries.
        var intCells: [Int] = [0, 1, totalCells, totalCells + 5]
        if totalCells > 1 {
            for _ in 0..<10 {
                intCells.append(rng.range(totalCells + 1))
            }
        }
        for c in Array(Set(intCells)).sorted() {
            let mark = layout.mark(beforeCell: c)
            let res = walker.byte(atOrAfterCell: c, from: mark, limit: spec.bytes.count)
            cellAtOrAfter.append((c, res.byte, res.cell))
        }

        // Per-row cell -> byte queries (matching EditorLayout.byte(_:row:cell:)).
        let rowCount = layout.rowCount
        var sampleRows: [Int] = [0]
        if rowCount > 1 {
            sampleRows.append(1)
            sampleRows.append(rowCount / 2)
            sampleRows.append(rowCount - 1)
        }
        for r in Array(Set(sampleRows)).sorted() {
            let rr = layout.rowRange(r)
            let isLastRow = (r == rowCount - 1)
            let rowStartCell = layout.rows[r].cell
            let rowEndCell = isLastRow ? totalCells : layout.rows[r + 1].cell
            let span = max(1, rowEndCell - rowStartCell)
            let rowQs = [
                rowStartCell * 4 - 4,
                rowStartCell * 4,
                rowStartCell * 4 + span * 2,
                rowEndCell * 4 - 1,
                rowEndCell * 4 + 40,
            ]
            for q in rowQs {
                let target = Double(q) / 4.0
                let cFloor = max(0, Int(target))
                let mark = layout.mark(beforeCell: cFloor, row: r)
                var b = walker.byte(nearestCell: target, from: mark, limit: rr.upperBound)
                if !isLastRow && b >= rr.upperBound && rr.upperBound > rr.lowerBound {
                    b = previousBoundary(spec.bytes, rr.upperBound)
                }
                rowCellToByte.append((r, q, b))
            }
        }
    }

    let wrapJSON = spec.wrapColumns.map { String($0) } ?? "null"
    let btcJSON = byteToCell.map(String.init).joined(separator: ",")
    let btrJSON = byteToRow.map(String.init).joined(separator: ",")
    let ctbJSON = cellToByte.map { "[\($0.0),\($0.1)]" }.joined(separator: ",")
    let caoaJSON = cellAtOrAfter.map { "[\($0.0),\($0.1),\($0.2)]" }.joined(separator: ",")
    let rctbJSON = rowCellToByte.map { "[\($0.0),\($0.1),\($0.2)]" }.joined(separator: ",")

    return """
    {"name":"\(spec.name)","bytes_hex":"\(hexEncode(spec.bytes))","tab_width":\(spec.tabWidth),"wrap_columns":\(wrapJSON),"ascii_width":\(spec.mode.asciiWidth),"width_mode":"\(spec.mode.rawValue)","total_cells":\(totalCells),"rows":[\(rowsStr)],"checkpoints":[\(checkpointsStr)],"byte_to_cell":[\(btcJSON)],"byte_to_row":[\(btrJSON)],"cell_to_byte":[\(ctbJSON)],"cell_at_or_after":[\(caoaJSON)],"row_cell_to_byte":[\(rctbJSON)]}
    """
}

let outPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "core/tests/fixtures/layout.json"
let outURL = URL(fileURLWithPath: outPath)
try FileManager.default.createDirectory(
    at: outURL.deletingLastPathComponent(),
    withIntermediateDirectories: true
)

let cases = buildCases()
var queryRng = SplitMix64(seed: 0x00F1_7000_BEEF_1234)

let fwJSON = fullWidthOverrides.map { "[\($0.0),\($0.1)]" }.joined(separator: ",")
let natJSON = naturalOverrides.map { "[\($0.0),\($0.1)]" }.joined(separator: ",")
let casesJSON = cases.map { emitCaseJSON($0, rng: &queryRng) }.joined(separator: ",\n")

let fullJSON = """
{
"schema_version":1,
"full_width_overrides":[\(fwJSON)],
"natural_overrides":[\(natJSON)],
"cases":[
\(casesJSON)
]
}
"""

try fullJSON.write(to: outURL, atomically: true, encoding: .utf8)
print("Wrote \(cases.count) layout fixture cases (\(fullJSON.utf8.count) bytes) to \(outPath)")
