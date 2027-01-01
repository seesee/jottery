import Foundation
import os

/// One request and its reply, of which no more is read than it may have: the size is only
/// known once it has arrived, and the server could send without end.
///
/// A redirect isn't followed. It would take the API key, or what is being sent, to an
/// address the user never entered.
final class BoundedTransfer: NSObject, URLSessionDataDelegate, Sendable {

    struct Reply: Sendable {
        let status: Int
        let retryAfter: String?
        /// Of a refusal, at most the first so many bytes, `maxRefusalBytes` unless it's asked for more.
        let body: Data
    }

    /// Enough for any refusal of the server's. A proxy's page can be cut short: only the
    /// status counts then.
    static let maxRefusalBytes = 64 * 1024

    private struct State {
        var continuation: CheckedContinuation<Reply, any Error>?
        var task: URLSessionTask?
        var isCancelled = false
        var status: Int?
        var retryAfter: String?
        var body = Data()
        /// Why this stopped the task itself, if it did.
        var stopped: Stop?
    }

    private enum Stop { case tooLarge, enoughOfARefusal }

    private let maxBytes, maxRefusalBytes: Int
    private let state = OSAllocatedUnfairLock(initialState: State())

    private init(maxBytes: Int, maxRefusalBytes: Int) {
        (self.maxBytes, self.maxRefusalBytes) = (maxBytes, maxRefusalBytes)
    }

    /// Throws `SealedSyncError.replyTooLarge`, or what URLSession does. `makeTask` returns nil
    /// if no more requests may be made. The task is started as part of making it, so none
    /// can be left waiting in a session that has ended.
    static func reply(
        maxBytes: Int, maxRefusalBytes: Int = BoundedTransfer.maxRefusalBytes,
        makeTask: @Sendable (_ start: @Sendable (URLSessionDataTask) -> Void) -> Bool
    ) async throws -> Reply {
        let transfer = BoundedTransfer(maxBytes: maxBytes, maxRefusalBytes: maxRefusalBytes)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                transfer.state.withLock { $0.continuation = continuation }
                let isStarted = makeTask { task in
                    task.delegate = transfer
                    let isCancelled = transfer.state.withLock { state in
                        state.task = task
                        return state.isCancelled
                    }
                    task.resume()
                    if isCancelled { task.cancel() }
                }
                if !isStarted { transfer.finish(.failure(SealedSyncError.cancelled)) }
            }
        } onCancel: {
            transfer.state.withLock { state in
                state.isCancelled = true
                return state.task
            }?.cancel()
        }
    }

    private func finish(_ result: Result<Reply, any Error>) {
        state.withLock { state in
            defer { state.continuation = nil }
            return state.continuation
        }?.resume(with: result)
    }

    // MARK: - URLSessionDataDelegate

    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }

    func urlSession(
        _ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
        completionHandler: @escaping @Sendable (URLSession.ResponseDisposition) -> Void
    ) {
        let http = response as? HTTPURLResponse
        let status = http?.statusCode
        let retryAfter = http?.value(forHTTPHeaderField: "Retry-After")
        let expected = response.expectedContentLength
        let goesOn = state.withLock { state in
            state.status = status
            state.retryAfter = retryAfter
            guard let status, Self.isSuccess(status) else { return true }
            guard expected <= Int64(maxBytes) else {
                state.stopped = .tooLarge
                return false
            }
            // Growing as it arrives could take twice the memory
            if expected > 0 { state.body.reserveCapacity(Int(expected)) }
            return true
        }
        completionHandler(goesOn ? .allow : .cancel)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        let isEnough = state.withLock { state in
            guard state.stopped == nil else { return true }
            let isSuccess = state.status.map(Self.isSuccess) ?? false
            let room = (isSuccess ? maxBytes : maxRefusalBytes) - state.body.count
            if data.count <= room {
                state.body.append(data)
                return false
            }
            if isSuccess {
                state.stopped = .tooLarge
                state.body = Data()
            } else {
                state.stopped = .enoughOfARefusal
                state.body.append(data.prefix(room))
            }
            return true
        }
        if isEnough { dataTask.cancel() }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: (any Error)?) {
        let result: Result<Reply, any Error> = state.withLock { state in
            if state.stopped == .tooLarge { return .failure(SealedSyncError.replyTooLarge) }
            if let error, state.stopped == nil { return .failure(error) }
            guard let status = state.status else { return .failure(SealedSyncError.unreadableReply) }
            defer { state.body = Data() }
            return .success(Reply(status: status, retryAfter: state.retryAfter, body: state.body))
        }
        finish(result)
    }

    private static func isSuccess(_ status: Int) -> Bool { (200...299).contains(status) }
}
