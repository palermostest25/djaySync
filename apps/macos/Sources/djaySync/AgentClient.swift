import Darwin
import Foundation

/// JSON-lines client for the background agent's Unix socket
/// (~/Library/Application Support/djaySync/agent.sock, mode 0600). One
/// short-lived connection per request; all I/O happens off the main thread.
final class AgentClient: @unchecked Sendable {
    struct AgentError: LocalizedError {
        let message: String
        var errorDescription: String? { message }
    }

    static let shared = AgentClient()

    let socketPath: String
    private let queue = DispatchQueue(label: "com.djaysync.agent-client", qos: .userInitiated, attributes: .concurrent)
    private var nextId = 1
    private let lock = NSLock()

    init(socketPath: String = AgentClient.defaultSocketPath) {
        self.socketPath = socketPath
    }

    static var defaultSocketPath: String {
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
        return support.appendingPathComponent("djaySync/agent.sock").path
    }

    var isReachable: Bool {
        (try? withSocket(timeout: 2) { _ in true }) ?? false
    }

    /// Call a method and decode its result.
    func call<T: Decodable>(_ method: String, _ params: [String: Any] = [:], as type: T.Type = T.self, timeout: Int = 30) async throws -> T {
        let data = try await callData(method, params, timeout: timeout)
        let dec = JSONDecoder()
        dec.keyDecodingStrategy = .convertFromSnakeCase
        do {
            return try dec.decode(T.self, from: data)
        } catch {
            throw AgentError(message: "Unexpected response from the background agent (\(method)).")
        }
    }

    /// Call a method whose result is ignored.
    func send(_ method: String, _ params: [String: Any] = [:], timeout: Int = 30) async throws {
        _ = try await callData(method, params, timeout: timeout)
    }

    func callData(_ method: String, _ params: [String: Any], timeout: Int) async throws -> Data {
        lock.lock()
        let id = nextId
        nextId += 1
        lock.unlock()
        let request: [String: Any] = ["id": id, "method": method, "params": params]
        let line = try JSONSerialization.data(withJSONObject: request) + Data([0x0A])
        return try await withCheckedThrowingContinuation { cont in
            queue.async {
                do {
                    let reply = try self.withSocket(timeout: timeout) { fd in
                        try Self.writeAll(fd, line)
                        return try Self.readLine(fd)
                    }
                    guard let obj = try JSONSerialization.jsonObject(with: reply) as? [String: Any] else {
                        throw AgentError(message: "Malformed reply from the background agent.")
                    }
                    if let err = obj["error"] as? [String: Any] {
                        throw AgentError(message: err["message"] as? String ?? "The background agent reported an error.")
                    }
                    // Re-encode just the result (may be null or a scalar).
                    let result = obj["result"] ?? NSNull()
                    cont.resume(returning: try JSONSerialization.data(withJSONObject: result, options: [.fragmentsAllowed]))
                } catch {
                    cont.resume(throwing: error)
                }
            }
        }
    }

    // MARK: - POSIX socket plumbing

    private func withSocket<T>(timeout: Int, _ body: (Int32) throws -> T) throws -> T {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw AgentError(message: "Could not create a socket.") }
        defer { close(fd) }
        var tv = timeval(tv_sec: timeout, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(socketPath.utf8)
        let capacity = MemoryLayout.size(ofValue: addr.sun_path)
        guard bytes.count < capacity else { throw AgentError(message: "The agent socket path is too long.") }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }
        let len = socklen_t(MemoryLayout<sockaddr_un>.size)
        let rc = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, len) }
        }
        guard rc == 0 else { throw AgentError(message: "The djaySync background agent is not running.") }
        return try body(fd)
    }

    private static func writeAll(_ fd: Int32, _ data: Data) throws {
        try data.withUnsafeBytes { (buf: UnsafeRawBufferPointer) in
            var off = 0
            while off < buf.count {
                let n = Darwin.write(fd, buf.baseAddress!.advanced(by: off), buf.count - off)
                if n <= 0 { throw AgentError(message: "Lost connection to the background agent.") }
                off += n
            }
        }
    }

    private static func readLine(_ fd: Int32) throws -> Data {
        var out = Data()
        var chunk = [UInt8](repeating: 0, count: 64 * 1024)
        while true {
            let n = Darwin.read(fd, &chunk, chunk.count)
            if n <= 0 { throw AgentError(message: "The background agent did not answer in time.") }
            if let nl = chunk[0..<n].firstIndex(of: 0x0A) {
                out.append(contentsOf: chunk[0..<nl])
                return out
            }
            out.append(contentsOf: chunk[0..<n])
            if out.count > 32 * 1024 * 1024 { throw AgentError(message: "Reply from the background agent is too large.") }
        }
    }
}
