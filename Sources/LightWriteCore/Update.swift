import CLightWriteFFI

public final class ReleaseUpdate: @unchecked Sendable {
    private let raw: OpaquePointer
    public let version: String

    public init?() throws {
        var out: OpaquePointer?
        let status = lw_update_check(&out)
        guard status == LW_STATUS_OK else { throw CoreError.last(status) }
        guard let out else { return nil }
        raw = out
        let v = lw_update_version(out)
        version = String(decoding: UnsafeBufferPointer(start: v.ptr, count: v.len), as: UTF8.self)
    }

    deinit { lw_update_free(raw) }

    public func prepare() throws -> PreparedUpdate {
        var out: OpaquePointer?
        let status = lw_update_prepare(raw, &out)
        guard status == LW_STATUS_OK, let out else { throw CoreError.last(status) }
        return PreparedUpdate(raw: out)
    }
}

public final class PreparedUpdate {
    private var raw: OpaquePointer?
    fileprivate init(raw: OpaquePointer) { self.raw = raw }

    public func install() throws {
        guard let handle = raw else { return }
        raw = nil
        let status = lw_update_finish(handle, true)
        guard status == LW_STATUS_OK else { throw CoreError.last(status) }
    }

    deinit { if let raw { lw_update_finish(raw, false) } }
}
