import Foundation
import os

/// A client for version 2 of the sync protocol, for one vault: every request for items and files
/// names its generation and key id. docs/sync-protocol.md is the contract. Without a vault, as for a
/// device that hasn't joined yet, it can only ask about the account's, and write its key.
///
/// It sends each request once and leaves it to the sync to try again. The one exception is a
/// push that is refused for something in it, which goes again in halves. Everything it
/// throws is a `SealedSyncError`, but for what its caller's own closures throw.
///
/// It makes its requests as `SyncClient` does: the same address, TLS rules and lack of a
/// cache and cookies. Only the time limits differ, and that no redirect is followed.
///
/// Runs only for accounts of a server with `SEALED_SYNC`, but for the question how the account is kept
/// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
actor SealedClient {

    /// How long a request may take. URLSession counts these from the last byte either way, so a
    /// slow line that still moves isn't cut off, and a connection that has died is.
    enum TimeLimit {
        /// For the vault and the status.
        static let small: TimeInterval = 30
        /// With items or a file. The server handles only so many of those at once, and says nothing
        /// while one waits its turn.
        static let bulk: TimeInterval = 2 * 60
        /// In all, however well it goes, so that a server can't hold a sync by a byte a minute. The
        /// server gives up on a request after 15 minutes, with a 408 that this leaves the time to
        /// come, and an hour is for the reply.
        static let whole: TimeInterval = 76 * 60
    }

    /// The most that is read of a reply, and so held in memory.
    enum ReplyLimit {
        static let small = 64 * 1024
        /// A page is 16 MiB as the server counts, which is a third more as JSON, or one item by
        /// itself. Of a push, the reply has as much, or the first rejection's two copies, of 11 MiB
        /// each unless the operator allows more: 30 MiB as JSON. This leaves room for that.
        static let items = 64 * 1024 * 1024
        /// The largest that a server takes, unless its operator has raised `MAX_PAYLOAD_SIZE`.
        static let file = 100 * 1024 * 1024
    }

    /// What a push starts at, as the server counts: an account's upload limit is 5 MB unless its
    /// operator changed it, and no reply says what it is.
    static let firstPushBytes = 4 * 1024 * 1024
    /// Halving stops lowering the limit here, so that one refusal after another can't end in a
    /// request for each item.
    static let leastPushBytes = 64 * 1024

    private let endpoint: String
    private let apiKey: String
    private let joined: (generation: Int, keys: SyncKeys)?
    private let session: URLSession
    /// Whether `stop` was called.
    private let isStopped = OSAllocatedUnfairLock(initialState: false)
    /// The size that a push is cut at, which goes down as the server refuses.
    private(set) var pushBytes = SealedClient.firstPushBytes

    /// `configuration` is only for tests, as `SyncClient`'s is.
    init(
        endpoint: String, apiKey: String, generation: Int, keys: SyncKeys,
        configuration: URLSessionConfiguration = SealedClient.defaultConfiguration
    ) {
        self.init(endpoint, apiKey, joined: (generation, keys), configuration)
    }

    init(endpoint: String, apiKey: String, configuration: URLSessionConfiguration = SealedClient.defaultConfiguration) {
        self.init(endpoint, apiKey, joined: nil, configuration)
    }

    private init(
        _ endpoint: String, _ apiKey: String, joined: (generation: Int, keys: SyncKeys)?, _ configuration: URLSessionConfiguration
    ) {
        self.endpoint = endpoint.hasSuffix("/") ? String(endpoint.dropLast()) : endpoint
        self.apiKey = apiKey
        self.joined = joined
        session = URLSession(configuration: configuration)
    }

    /// The vault that a request for items or files is about.
    private var vaultName: (generation: Int, keys: SyncKeys) {
        get throws {
            guard let joined else { throw SealedSyncError.notSendable }
            return joined
        }
    }

    deinit {
        session.finishTasksAndInvalidate()
    }

    static var defaultConfiguration: URLSessionConfiguration {
        let config = SyncClient.defaultConfiguration
        config.timeoutIntervalForRequest = TimeLimit.bulk
        config.timeoutIntervalForResource = TimeLimit.whole
        return config
    }

    /// End every request, now, and make no more: the app is locking, or this device leaves the
    /// account. They throw `cancelled`.
    nonisolated func stop() {
        isStopped.withLock { isStopped in
            isStopped = true
            session.invalidateAndCancel()
        }
    }

    // MARK: - The vault

    /// Where the account stands, whatever this client's own generation and key.
    func vault() async throws -> SealedVault {
        try decoded(await send("GET", "vault", idle: TimeLimit.small, maxBytes: ReplyLimit.small))
    }

    /// What a wrapped key may go over.
    enum KeyCondition: Equatable, Sendable {
        /// Nothing: it's the first key of an account that is empty.
        case first
        /// The one that was written at this time, as the server said it.
        case written(at: String)
        /// Any wrapping of the same key.
        case any
    }

    private struct KeyRequest: Encodable {
        let generation: Int
        let keyId, wrappedKey: String
        let replace: Bool?
    }

    private struct KeyReply: Decodable { let generation: Int, keyUpdatedAt: String }

    /// Store an account's first key, or a new wrapping of the one it has, which is named whatever this
    /// client's own is. Returns the time that the server has it written at.
    ///
    /// `vaultChanged`: the account isn't what the condition says, or has another key. `keyChanged`: the key
    /// has been written since, or for the first key, it's there already.
    func putKey(_ wrapped: String, keyId: String, generation: Int, over condition: KeyCondition) async throws -> String {
        var (replace, ifMatch) = (Bool?.none, String?.none)
        switch condition {
        case .first: replace = false
        case .any: replace = true
        case .written(let time): ifMatch = time
        }
        let body = KeyRequest(generation: generation, keyId: keyId, wrappedKey: wrapped, replace: replace)
        let reply: KeyReply = try decoded(await send(
            "PUT", "vault/key", body: json(body), type: "application/json", ifMatch: ifMatch, idle: TimeLimit.small,
            maxBytes: ReplyLimit.small
        ))
        guard reply.generation == generation, SealedVault.isKeyTime(reply.keyUpdatedAt) else {
            throw SealedSyncError.unreadableReply
        }
        return reply.keyUpdatedAt
    }

    /// All that is needed to know the server's reply from a proxy's page.
    private struct Status: Decodable { let clientId: String }

    /// Why version 2 doesn't take this device: a server from before it answers its paths with
    /// 401, even to a key that works.
    private func reasonForNoVersion2(otherwise: SealedSyncError) async -> SealedSyncError {
        do {
            let reply = try await reply(
                to: request("GET", version: "v1", "sync/status", idle: TimeLimit.small), maxBytes: ReplyLimit.small
            )
            switch reply.status {
            case 200:
                let _: Status = try decoded(reply)
                return .oldServer
            case 401: return .revoked
            case 404: return otherwise
            // Not the server's verdict on what was sent
            case 400, 413: return .unexpected(status: reply.status)
            default: return Self.refusal(reply)
            }
        } catch {
            return error as? SealedSyncError ?? .connectionLost
        }
    }

    // MARK: - Items

    private struct PushRequest: Encodable {
        let generation: Int
        let keyId: String
        let items: [SealedItem]
    }

    private struct PullRequest: Encodable {
        let generation: Int
        let keyId, cursor: String
        let limit: Int
    }

    /// Push any number of items, in as many requests as it takes, and hand over the answer to
    /// each as it comes: a later one may fail. `items` is only read as far as the next request
    /// needs. Versions that follow their note go in the same request, if they fit.
    ///
    /// An item that the server refuses by itself has that for its result. Anything else that goes
    /// wrong is thrown, and the items without a result may or may not have arrived.
    func pushItems(
        _ items: some Sequence<OutgoingItem> & Sendable, answered: @Sendable (PushAnswer) async throws -> Void
    ) async throws {
        var parts = PushParts(items.makeIterator())
        while let part = parts.next(maxBytes: pushBytes) {
            _ = try await push(part, answered)
        }
    }

    /// Returns whether no item was refused by itself.
    private func push(
        _ part: [OutgoingItem], _ answered: @Sendable (PushAnswer) async throws -> Void
    ) async throws -> Bool {
        let answer: PushAnswer
        let refusal: PushResult.Refusal
        do {
            answer = try await pushOnce(part)
            try await answered(answer)
            return true
        } catch PartRefused.tooLarge {
            refusal = .tooLarge
        } catch PartRefused.badRequest {
            refusal = .badRequest
        }

        if part.count == 1 {
            let results = part.map {
                PushResult(kind: $0.item.kind, id: $0.item.id, token: $0.token, rev: $0.item.rev, outcome: .refused(refusal))
            }
            try await answered(PushAnswer(results: results, missingBlobs: []))
            return false
        }

        let size = part.reduce(0) { $0 + SealedRules.countedSize(of: $1.item) }
        let middle = refusal == .tooLarge ? Self.middle(of: part, size: size) : part.count / 2
        let first = try await push(Array(part[..<middle]), answered)
        let second = try await push(Array(part[middle...]), answered)
        // If one item was the reason, the others can go as they did
        if refusal == .tooLarge, first, second {
            pushBytes = max(min(pushBytes, size / 2), Self.leastPushBytes)
        }
        return first && second
    }

    /// Where to cut a part so that both halves have something, and about the same size.
    private static func middle(of part: [OutgoingItem], size: Int) -> Int {
        var before = 0
        for (index, item) in part.enumerated().dropLast() {
            before += SealedRules.countedSize(of: item.item)
            if before >= size / 2 { return index + 1 }
        }
        return part.count - 1
    }

    /// A refusal that isn't the whole push's: which item it's about, halving finds out.
    private enum PartRefused: Error { case tooLarge, badRequest }

    private func pushOnce(_ part: [OutgoingItem]) async throws -> PushAnswer {
        let reply: PushReply
        let (generation, keys) = try vaultName
        do {
            reply = try await post(
                "sync/push", PushRequest(generation: generation, keyId: keys.keyId, items: part.map(\.item))
            )
        } catch SealedSyncError.tooLarge {
            throw PartRefused.tooLarge
        } catch SealedSyncError.badRequest {
            throw PartRefused.badRequest
        }
        guard let answer = reply.answer(to: part) else { throw SealedSyncError.unreadableReply }
        return answer
    }

    /// The items stored since `cursor`, `""` being the beginning. `limit` is 1 to 500.
    func pull(cursor: String, limit: Int = 100) async throws -> SealedPage {
        let limit = min(max(limit, 1), SealedRules.maxPageItems)
        let (generation, keys) = try vaultName
        let page: SealedPage = try await post(
            "sync/pull", PullRequest(generation: generation, keyId: keys.keyId, cursor: cursor, limit: limit)
        )
        guard page.answers(cursor: cursor, limit: limit) else { throw SealedSyncError.unreadableReply }
        return page
    }

    /// One item again, if its copy didn't open.
    func item(kind: String, id: String) async throws -> SealedItem {
        guard SealedRules.isKind(kind) else { throw SealedSyncError.notSendable }
        let path = try path("items/\(kind)", id)
        let item: SealedItem = try decoded(await send("GET", path, findsOne: true, maxBytes: ReplyLimit.items))
        guard item.kind == kind, item.id.hasSameBytes(as: id) else { throw SealedSyncError.unreadableReply }
        return item
    }

    // MARK: - Files

    /// Seal a file and send it. Once this returns, the server has a file under `id`: this one, or
    /// one it was sent before. `contents` is asked for the file here so that it can go from
    /// memory once it's sealed.
    func putFile(id: String, contents: @Sendable () throws -> Data) async throws {
        try await putFile(id: id, sealed: seal(id, contents))
    }

    private func seal(_ id: String, _ contents: () throws -> Data) throws -> Data {
        let (contents, keys) = (try contents(), try vaultName.keys)
        // Only an id with a line feed in it, or a file far too long
        do { return try keys.sealBlob(id: id, contents) } catch { throw SealedSyncError.notSendable }
    }

    /// For `putFile(id:contents:)`, and for tests, which fix the nonce.
    func putFile(id: String, sealed: Data) async throws {
        let reply = try await send(
            "PUT", path("blobs", id), body: sealed, type: "application/octet-stream", findsOne: true,
            maxBytes: ReplyLimit.small
        )
        guard [200, 201].contains(reply.status) else { throw SealedSyncError.unreadableReply }
    }

    /// Fetch a file and open it. `notFound` means that the server hasn't got it, perhaps yet, and
    /// `unverifiedFile` that what it sent isn't the file.
    func file(id: String) async throws -> Data {
        let reply = try await send("GET", path("blobs", id), findsOne: true, maxBytes: ReplyLimit.file)
        guard reply.status == 200 else { throw SealedSyncError.unreadableReply }
        let keys = try vaultName.keys
        do { return try keys.openBlob(id: id, reply.body) } catch { throw SealedSyncError.unverifiedFile }
    }

    /// The same as the server has it, which may not be the file. Nil if it hasn't got it.
    func sealedFile(id: String) async throws -> Data? {
        do {
            let reply = try await send("GET", path("blobs", id), findsOne: true, maxBytes: ReplyLimit.file)
            guard reply.status == 200 else { throw SealedSyncError.unreadableReply }
            return reply.body
        } catch SealedSyncError.notFound {
            return nil
        }
    }

    /// Whether the server has a file, without fetching it. A proxy that won't pass a HEAD gets the
    /// full request instead.
    func hasFile(id: String) async throws -> Bool {
        do {
            // A HEAD's answer tells the length of the file, but has none of it
            _ = try await send("HEAD", path("blobs", id), findsOne: true, maxBytes: ReplyLimit.file)
            return true
        } catch SealedSyncError.notFound {
            return false
        } catch SealedSyncError.unexpected(status: 405) {
            do { _ = try await file(id: id) } catch SealedSyncError.notFound { return false }
            return true
        }
    }

    /// An address drops `.` and `..` even when they're escaped, so those can't be asked for.
    private func path(_ route: String, _ id: String) throws -> String {
        guard SealedRules.isId(id), id != ".", id != ".." else { throw SealedSyncError.notSendable }
        let (generation, keys) = try vaultName
        return "\(route)/\(SyncEndpoint.encodeComponent(id))"
            + "?generation=\(generation)&keyId=\(SyncEndpoint.encodeComponent(keys.keyId))"
    }

    // MARK: - Requests

    func json(_ body: some Encodable) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        guard let json = try? encoder.encode(body) else { throw SealedSyncError.notSendable }
        return json
    }

    private func post<Body: Encodable, Reply: Decodable>(_ path: String, _ body: Body) async throws -> Reply {
        try decoded(await send("POST", path, body: json(body), type: "application/json", maxBytes: ReplyLimit.items))
    }

    /// Send a request to version 2. Throws unless it succeeds. `findsOne`: a 404 only says that
    /// there's no such item or file. Elsewhere it says that there's no version 2, as a proxy in front
    /// of an older server may, where the server itself says 401.
    func send(
        _ method: String, _ path: String, body: Data? = nil, type: String? = nil, ifMatch: String? = nil,
        findsOne: Bool = false, idle: TimeInterval = TimeLimit.bulk, maxBytes: Int,
        maxRefusalBytes: Int = BoundedTransfer.maxRefusalBytes
    ) async throws -> BoundedTransfer.Reply {
        var request = try request(method, version: "v2", path, idle: idle)
        request.httpBody = body
        if let type { request.setValue(type, forHTTPHeaderField: "Content-Type") }
        if let ifMatch { request.setValue(ifMatch, forHTTPHeaderField: "If-Match") }
        let reply = try await reply(to: request, maxBytes: maxBytes, maxRefusalBytes: maxRefusalBytes)
        guard !(200...299).contains(reply.status) else { return reply }
        if reply.status == 401 { throw await reasonForNoVersion2(otherwise: .revoked) }
        if reply.status == 404, !findsOne { throw await reasonForNoVersion2(otherwise: .unexpected(status: 404)) }
        throw Self.refusal(reply)
    }

    /// Send a request to version 1, as a device that moves an account from it. A 404 says that there's none.
    func sendOld(
        _ method: String, _ path: String, body: Data? = nil, idle: TimeInterval = TimeLimit.bulk, maxBytes: Int
    ) async throws -> BoundedTransfer.Reply {
        var request = try request(method, version: "v1", path, idle: idle)
        request.httpBody = body
        if body != nil { request.setValue("application/json", forHTTPHeaderField: "Content-Type") }
        request.setValue("2", forHTTPHeaderField: "Jottery-Format")
        let reply = try await reply(to: request, maxBytes: maxBytes)
        guard !(200...299).contains(reply.status) else { return reply }
        throw reply.status == 401 ? .revoked : Self.refusal(reply)
    }

    private func request(_ method: String, version: String, _ path: String, idle: TimeInterval) throws -> URLRequest {
        guard let url = try? SyncEndpoint.apiURL(endpoint: endpoint, apiVersion: version, path: path) else {
            throw SealedSyncError.badAddress
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.timeoutInterval = idle
        request.setValue("Bearer \(apiKey)", forHTTPHeaderField: "Authorization")
        return request
    }

    private func reply(
        to request: URLRequest, maxBytes: Int, maxRefusalBytes: Int = BoundedTransfer.maxRefusalBytes
    ) async throws -> BoundedTransfer.Reply {
        do {
            return try await BoundedTransfer.reply(maxBytes: maxBytes, maxRefusalBytes: maxRefusalBytes) { [isStopped, session] start in
                // Under the lock, as a session that has ended stops the app if it's asked for a task
                isStopped.withLock { isStopped in
                    if !isStopped { start(session.dataTask(with: request)) }
                    return !isStopped
                }
            }
        } catch let error as SealedSyncError {
            throw error
        } catch {
            throw Self.failure(error)
        }
    }

    func decoded<Value: Decodable>(_ reply: BoundedTransfer.Reply, status: Int = 200) throws -> Value {
        // The decoder's own error can quote the reply
        guard reply.status == status, ReplyShape.isParsable(reply.body),
              let value = try? JSONDecoder().decode(Value.self, from: reply.body) else {
            throw SealedSyncError.unreadableReply
        }
        return value
    }

    // MARK: - What went wrong

    private struct Refusal: Decodable {
        struct Absent: Decodable { let items: [Name], blobs: [String] }
        struct Name: Decodable { let kind, id: String }
        struct Mover: Decodable { let device, lastActivity: String? }

        let code: String?
        /// Of a copy that isn't complete. One that can't be read is as good as none.
        let absent: AbsentNames?
        let mover: SealedMover

        private enum CodingKeys: String, CodingKey { case code, absent }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            code = try fields.decodeIfPresent(String.self, forKey: .code)
            let names = try? fields.decodeIfPresent(Absent.self, forKey: .absent)
            absent = names.flatMap { names in
                guard names.items.count + names.blobs.count <= SealedRules.maxAbsent else { return nil }
                return AbsentNames(items: names.items.map { ItemKey(kind: $0.kind, id: $0.id) }, files: names.blobs)
            }
            let said = try? Mover(from: decoder)
            mover = SealedMover(device: said?.device, lastActivity: said?.lastActivity)
        }
    }

    private static func refusal(_ reply: BoundedTransfer.Reply) -> SealedSyncError {
        let refusal = ReplyShape.isParsable(reply.body) ? try? JSONDecoder().decode(Refusal.self, from: reply.body) : nil
        let code = refusal?.code
        func wait() -> TimeInterval { SyncClient.retryWait(header: reply.retryAfter, body: nil) }
        switch (reply.status, code) {
        case (400, _): return .badRequest
        case (403, "sealed_sync_off"): return .sealedSyncOff
        case (403, _): return .disabled
        case (404, _): return .notFound
        case (408, _): return .timedOut(retryAfter: wait())
        case (409, "vault_changed"): return .vaultChanged
        case (409, "key_changed"): return .keyChanged
        case (409, "move_in_progress"): return .moveInProgress(refusal?.mover ?? SealedMover(device: nil, lastActivity: nil))
        case (409, "move_lost"): return .moveLost
        case (409, "copy_changed"): return .copyChanged
        case (409, "copy_incomplete"): return .copyIncomplete(refusal?.absent)
        // Version 1, of an account that has been moved
        case (426, "update_required"): return .vaultChanged
        case (413, _): return .tooLarge
        case (429, _), (503, _): return .busy(retryAfter: wait())
        case (507, _): return .storageQuotaExceeded
        case (500...599, _): return .serverFault(status: reply.status)
        default: return .unexpected(status: reply.status)
        }
    }

    /// URLSession's own errors name the address, with an item's id in it.
    private static func failure(_ error: any Error) -> SealedSyncError {
        guard let code = (error as? URLError)?.code else { return .connectionLost }
        switch code {
        case .cancelled: return .cancelled
        case .timedOut: return .timedOut(retryAfter: nil)
        case .notConnectedToInternet, .cannotFindHost, .dnsLookupFailed, .cannotConnectToHost,
             .dataNotAllowed, .internationalRoamingOff, .callIsActive:
            return .offline
        case .secureConnectionFailed, .serverCertificateHasBadDate, .serverCertificateUntrusted,
             .serverCertificateHasUnknownRoot, .serverCertificateNotYetValid, .clientCertificateRejected,
             .clientCertificateRequired, .appTransportSecurityRequiresSecureConnection:
            return .insecureConnection
        case .badURL, .unsupportedURL: return .badAddress
        default: return .connectionLost
        }
    }
}

/// Cuts what is to be pushed into requests: at most 1,000 items and so many bytes as the
/// server counts them, but always one item.
struct PushParts<Items: IteratorProtocol<OutgoingItem>> {
    private var items: Items
    /// Taken from `items`, but not yet in a request.
    private var ahead: OutgoingItem?

    init(_ items: Items) {
        self.items = items
        ahead = self.items.next()
    }

    private struct Part {
        var items: [OutgoingItem] = []
        var bytes = 0
        var names: Set<ItemKey> = []

        /// One request can't name an item twice.
        func hasRoom(for other: Part, maxBytes: Int) -> Bool {
            items.count + other.items.count <= SealedRules.maxPushItems
                && bytes + other.bytes <= maxBytes && names.isDisjoint(with: other.names)
        }

        mutating func add(_ other: Part) {
            items += other.items
            bytes += other.bytes
            names.formUnion(other.names)
        }

        init() {}

        init(_ item: OutgoingItem) {
            items = [item]
            bytes = SealedRules.countedSize(of: item.item)
            names = [ItemKey(kind: item.item.kind, id: item.item.id)]
        }
    }

    /// What didn't fit in the last request.
    private var waiting: Part?

    mutating func next(maxBytes: Int) -> [OutgoingItem]? {
        guard var part = waiting ?? nextGroup(maxBytes: maxBytes) else { return nil }
        waiting = nil
        while let group = nextGroup(maxBytes: maxBytes) {
            guard part.hasRoom(for: group, maxBytes: maxBytes) else {
                waiting = group
                break
            }
            part.add(group)
        }
        return part.items
    }

    /// The next item, and the versions of the same note that follow it, as far as one request
    /// can hold them.
    private mutating func nextGroup(maxBytes: Int) -> Part? {
        guard let first = ahead else { return nil }
        var group = Part(first)
        ahead = items.next()
        let noteId = first.item.noteId ?? (first.item.kind == BodyItem.Kind.note.rawValue ? first.item.id : nil)
        while let noteId, let next = ahead, next.item.kind == BodyItem.Kind.version.rawValue,
              next.item.noteId?.hasSameBytes(as: noteId) == true {
            let version = Part(next)
            guard group.hasRoom(for: version, maxBytes: maxBytes) else { break }
            group.add(version)
            ahead = items.next()
        }
        return group
    }
}
