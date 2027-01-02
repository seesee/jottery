import Foundation
import os

@testable import Jottery

/// A server that answers from a script, without a network. Each has a host name of its own, so
/// that tests can run at once.
final class ScriptedServer: Sendable {
    struct Request: Sendable {
        let method, url: String
        let headers: [String: String]
        let body: Data
        /// How long the client would wait without a byte. Here it waits on: see `ScriptedTransport`.
        let timeout: TimeInterval

        /// Without the scheme, the host and `/api`.
        var path: String { String(url.drop { $0 != "/" }.dropFirst(2).drop { $0 != "/" }.dropFirst("/api".count)) }

        func json() throws -> [String: JSONValue] {
            try JSONDecoder().decode([String: JSONValue].self, from: body)
        }
    }

    enum Reply: Sendable {
        case status(Int, String = "", headers: [String: String] = [:])
        /// In as many parts as given, and with no word of its length.
        case parts(Int, [Data], headers: [String: String] = [:])
        case redirect(String)
        case failure(URLError.Code)
        /// The connection stays open, and nothing comes.
        case never
    }

    private struct State {
        var requests: [Request] = []
        var ended = 0
    }

    /// The answers that are being made, and who waits for the last of them.
    private struct Answering {
        var count = 0
        var waiting: [CheckedContinuation<Void, Never>] = []
    }

    let host = "\(UUID().uuidString.lowercased()).example"
    private let script: @Sendable (Request, _ count: Int) -> Reply
    private let state = OSAllocatedUnfairLock(initialState: State())
    private let answering = OSAllocatedUnfairLock(initialState: Answering())
    /// Says when a request has arrived, or was ended by the client.
    let events: AsyncStream<Void>
    private let happened: AsyncStream<Void>.Continuation

    private static let running = OSAllocatedUnfairLock(initialState: [String: ScriptedServer]())

    /// `script` gets each request and how many came before it.
    init(_ script: @escaping @Sendable (Request, _ count: Int) -> Reply) {
        self.script = script
        (events, happened) = AsyncStream.makeStream()
        Self.running.withLock { $0[host] = self }
    }

    /// One answer after the other, and the last one from then on.
    convenience init(_ replies: Reply...) {
        self.init { _, count in replies[min(count, replies.count - 1)] }
    }

    var requests: [Request] { state.withLock { $0.requests } }

    /// Has a client's requests come here.
    var configuration: URLSessionConfiguration {
        let configuration = SealedClient.defaultConfiguration
        configuration.protocolClasses = [ScriptedTransport.self]
        return configuration
    }

    func client(
        endpoint: String? = nil, generation: Int = 3, keys: SyncKeys = SealedSamples.keys
    ) -> SealedClient {
        SealedClient(
            endpoint: endpoint ?? "https://\(host)", apiKey: "the api key", generation: generation, keys: keys,
            configuration: configuration
        )
    }

    fileprivate static func answering(_ host: String?) -> ScriptedServer? {
        running.withLock { running in host.flatMap { running[$0] } }
    }

    /// Waits until no answer is being made. A client that stops waiting for one goes on at once, while the script, and
    /// whatever that does, isn't done yet.
    func hasAnswered() async {
        await withCheckedContinuation { waiting in
            let isDone = answering.withLock { state in
                if state.count > 0 { state.waiting.append(waiting) }
                return state.count == 0
            }
            if isDone { waiting.resume() }
        }
    }

    fileprivate func beginsAnswer() { answering.withLock { $0.count += 1 } }

    fileprivate func endsAnswer() {
        let waiting = answering.withLock { state -> [CheckedContinuation<Void, Never>] in
            state.count -= 1
            guard state.count == 0 else { return [] }
            defer { state.waiting = [] }
            return state.waiting
        }
        waiting.forEach { $0.resume() }
    }

    fileprivate func answer(_ request: Request) -> Reply {
        let count = state.withLock { state in
            state.requests.append(request)
            return state.requests.count - 1
        }
        happened.yield()
        return script(request, count)
    }

    fileprivate func ended() {
        happened.yield()
    }
}

private final class ScriptedTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    /// URLSession goes by the limit of the request that this returns. No client gives up here by the machine's clock: a
    /// script can have a person do all sorts of things first, which takes a busy machine more than the app's 30 seconds.
    /// A test that is about a limit answers with `.failure(.timedOut)`.
    override class func canonicalRequest(for request: URLRequest) -> URLRequest {
        let patient = (request as NSURLRequest).mutableCopy() as! NSMutableURLRequest
        if property(forKey: ownLimit, in: request) == nil { setProperty(request.timeoutInterval, forKey: ownLimit, in: patient) }
        patient.timeoutInterval = SealedClient.TimeLimit.whole
        return patient as URLRequest
    }
    private static let ownLimit = "the limit that the client gave it"
    override func stopLoading() { ScriptedServer.answering(request.url?.host)?.ended() }

    override func startLoading() {
        guard let client, let url = request.url else { return }
        guard let server = ScriptedServer.answering(url.host) else {
            client.urlProtocol(self, didFailWithError: URLError(.cannotFindHost))
            return
        }
        let asked = ScriptedServer.Request(
            method: request.httpMethod ?? "", url: url.absoluteString, headers: request.allHTTPHeaderFields ?? [:],
            body: request.httpBody ?? request.httpBodyStream.map(Self.read) ?? Data(),
            timeout: Self.property(forKey: Self.ownLimit, in: request) as? TimeInterval ?? request.timeoutInterval
        )
        // All requests of all tests start on one thread: a script that holds one would hold every other
        server.beginsAnswer()
        Thread.detachNewThread {
            let reply = server.answer(asked)
            server.endsAnswer()
            self.send(reply, from: url, to: client)
        }
    }

    private func send(_ reply: ScriptedServer.Reply, from url: URL, to client: any URLProtocolClient) {
        func respond(_ status: Int, _ headers: [String: String], _ parts: [Data]) {
            let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers)!
            client.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            parts.forEach { client.urlProtocol(self, didLoad: $0) }
            client.urlProtocolDidFinishLoading(self)
        }
        switch reply {
        case .status(let status, let body, let headers): respond(status, headers, body.isEmpty ? [] : [Data(body.utf8)])
        case .parts(let status, let parts, let headers): respond(status, headers, parts)
        case .redirect(let address):
            let response = HTTPURLResponse(
                url: url, statusCode: 307, httpVersion: "HTTP/1.1", headerFields: ["Location": address]
            )!
            client.urlProtocol(self, wasRedirectedTo: URLRequest(url: URL(string: address)!), redirectResponse: response)
            client.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client.urlProtocolDidFinishLoading(self)
        case .failure(let code): client.urlProtocol(self, didFailWithError: URLError(code))
        case .never: break
        }
    }

    private static func read(_ stream: InputStream) -> Data {
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 {
            data.append(buffer, count: count)
        }
        return data
    }
}
