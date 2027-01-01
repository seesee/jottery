import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Moving an account to a new sealed copy. What the server has in the end is opened and held against what it had,
/// worked out apart from the move.
@Suite(.lettingGo)
struct SealedMoveTests {
    @Test("The notes of an account are sealed, and all of them are there") func anOldAccountIsMovedWhole() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        #expect(await device.upgrades().said == "done: joined")
        let moved = try await device.hasMoved(from: old)
        #expect(moved.items.count == 11 && moved.files == [ID(40): "file 40", ID(41): "file 41", ID(42): "file 42", ID(44): "file 44"])
        #expect(moved.text(ID(1)) == "\u{FEFF}# Title\nbody")
        #expect(try device.text(ID(4)) == "text \(ID(4))" && device.text(ID(3)) == "bin: text \(ID(3))")
        // Once the move has begun, version 1 is asked as by a client that knows the next one
        let requests = device.server.requests.drop { !$0.isStart }.filter { $0.route.first == "v1" }
        #expect(requests.count > 4 && requests.allSatisfy { $0.headers["Jottery-Format"] == "2" })
    }

    @Test("An account that gets another key has the same notes, and the key before opens none") func aSealedAccountGetsAnotherKey() async throws {
        let device = try SealedDevice.toReplace()
        let before = try await device.opened()
        #expect(await device.replaces(with: Quick.password).said == "done: joined")
        let after = try await device.opened()
        #expect(device.server.vault(of: device.account).generation == 2 && after.keys.keyId != before.keys.keyId)
        #expect(after.items.mapValues(\.body) == before.items.mapValues(\.body) && after.files == before.files)
        #expect(after.items.mapValues(\.blobs) == before.items.mapValues(\.blobs))
        for (name, item) in after.items {
            let was = try #require(before.items[name])
            #expect(item.ancestors.count == was.ancestors.count && item.noteId == was.noteId)
            #expect(Set([item.rev] + item.ancestors).isDisjoint(with: [was.rev] + was.ancestors))
        }
        for item in device.server.vault(of: device.account).items.values.map(\.item) {
            #expect((try? item.sealed.open(with: before.keys)) ?? nil == nil, "\(item.name)")
        }
        #expect(try device.text(ID(1)) == "first" && device.moveRows() == 0)
    }
}
