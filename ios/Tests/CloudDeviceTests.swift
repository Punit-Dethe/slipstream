import CryptoKit
import XCTest
@testable import Slipstream

final class CloudDeviceTests: XCTestCase {
    private struct Fixtures: Decodable {
        struct Object: Decodable { let key, body: String }
        struct Reader: Decodable { let expected: String; let object: Int; let reader_members: [DeviceMember] }
        let now: Int64
        let objects: [Object]
        let cases: [Reader]
    }

    func testSharedIntroductionsAndReaderCases() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "cloud_devices", withExtension: "json"))
        let fixture = try JSONDecoder().decode(Fixtures.self, from: Data(contentsOf: url))
        let introductions = try fixture.objects.map { object in
            let bytes = Data(object.body.utf8)
            let intro = try XCTUnwrap(CloudIntroduction(key: object.key, body: bytes, now: fixture.now))
            XCTAssertNil(CloudIntroduction(key: object.key, body: bytes, now: intro.at - CloudIntroduction.future - 1))
            let changed = object.body.replacingOccurrences(of: "\"members\":[", with: "\"members\":[ ")
            XCTAssertNotEqual(changed, object.body)
            XCTAssertNil(CloudIntroduction(key: object.key, body: Data(changed.utf8), now: fixture.now))
            return intro
        }
        for test in fixture.cases {
            var list = DeviceList()
            for member in test.reader_members { list.records[member.id] = member }
            let intro = introductions[test.object]
            XCTAssertEqual(list.cloudCase(intro.writer, since: intro.since).rawValue, test.expected)
        }
    }

    func testPhoneStartsAloneAndExplicitSignInBeatsItsKnownRemoval() throws {
        let identity = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let id = identity.id
        var phone = DeviceList()
        let since = try phone.cloudSignIn(identity: identity, name: "iPhone", now: 100, explicit: true)
        XCTAssertEqual(phone.records[id]?.added.t, LibraryClock.at(since, 0, id))
        let join = try introduction(phone, identity: identity, since: since, at: 100)

        try phone.remove(id, identity: identity, now: 200)
        let leave = try introduction(phone, identity: identity, since: since, at: 200)
        XCTAssertFalse(leave.writer.live)
        XCTAssertEqual(phone.cloudCase(join.writer, since: join.since), .ignore)
        let returned = try phone.cloudSignIn(identity: identity, name: "iPhone", now: 150, explicit: true)
        XCTAssertEqual(returned, 201)
        let again = try introduction(phone, identity: identity, since: returned, at: 201)
        XCTAssertTrue(again.writer.live)
        XCTAssertEqual(again.writer.added.t, LibraryClock.at(returned, 0, id))

        let other = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        for ordering in [[join, leave, again], [again, leave, join], [leave, join, again]] {
            var reader = DeviceList()
            _ = try reader.cloudSignIn(identity: other, name: "Other phone", now: 150, explicit: true)
            reader.resolveCloud(ordering, own: other.id, now: 201)
            XCTAssertEqual(reader.records.count, 1)
            XCTAssertTrue(reader.dialableComputers.isEmpty)
        }
    }

    func testInterruptedReplacementAndWithdrawalOnFakeDrive() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let fake = try FakeDrive(root: root)
        let drive = fake.store()
        let disk = try Disk(root: root.appendingPathComponent("phone"))
        let identity = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let devices = try CloudDevices(drive: drive, directory: disk.root, disk: disk, identity: identity)
        _ = try await devices.signIn(name: "Original", now: 100)
        let initial = try await devices.sync([:], now: 100)
        let oldKey = try XCTUnwrap(initial.published)
        _ = try GroupStore(disk: disk).change { try $0.rename("Renamed", identity: identity, now: 200) }
        fake.wrongUploadChecksum = true
        do {
            _ = try await devices.sync([:], now: 200)
            XCTFail("The replacement had the wrong checksum")
        } catch CloudError.invalid {}
        let old = try await drive.list(key: oldKey)
        XCTAssertEqual(old.count, 1)

        fake.wrongUploadChecksum = false
        let reopened = try CloudDevices(drive: drive, directory: disk.root, disk: disk, identity: identity)
        let recovered = try await reopened.sync([:], now: 201)
        let newKey = try XCTUnwrap(recovered.published)
        XCTAssertNotEqual(newKey, oldKey)
        let oldAfterRecovery = try await drive.list(key: oldKey)
        XCTAssertTrue(oldAfterRecovery.isEmpty)
        let replacement = try await drive.list(key: newKey)
        let object = try XCTUnwrap(replacement.first)
        let body = try await drive.readSmall(object, maximum: CloudIntroduction.limit, directory: disk.root)
        XCTAssertEqual(CloudIntroduction(key: newKey, body: body, now: 201)?.writer.name.v, "Renamed")
        try await reopened.withdraw()
        let remaining = try await drive.list(key: newKey)
        XCTAssertTrue(remaining.isEmpty)
    }

    func testFailedLeaveKeepsDeviceLiveInGroupStore() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let fake = try FakeDrive(root: root)
        let disk = try Disk(root: root.appendingPathComponent("phone"))
        let identity = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let devices = try CloudDevices(drive: fake.store(), directory: disk.root, disk: disk, identity: identity)
        _ = try await devices.signIn(name: "My iPhone", now: 100)
        _ = try await devices.sync([:], now: 100)

        // 1. Expired Google sign-in fails before upload without marking the device removed locally.
        fake.revoked = true
        let expired = try CloudDevices(drive: fake.store(), directory: disk.root, disk: disk, identity: identity)
        do {
            _ = try await expired.leave(now: 200)
            XCTFail("Expected leave to fail when Google sign-in is expired")
        } catch CloudError.signInAgain {}
        XCTAssertEqual(try GroupStore(disk: disk).load().records[identity.id]?.live, true)

        // 2. Upload verification failure after writing journal.pending also rolls back cleanly.
        fake.revoked = false
        fake.wrongUploadChecksum = true
        do {
            _ = try await expired.leave(now: 205)
            XCTFail("Expected leave to fail on upload verification error")
        } catch CloudError.invalid {}
        XCTAssertEqual(try GroupStore(disk: disk).load().records[identity.id]?.live, true)

        fake.wrongUploadChecksum = false
        let reopened = try CloudDevices(drive: fake.store(), directory: disk.root, disk: disk, identity: identity)
        let afterRecovery = try await reopened.sync([:], now: 210)
        XCTAssertFalse(afterRecovery.removed)
        XCTAssertNil(afterRecovery.published)
        XCTAssertEqual(try GroupStore(disk: disk).load().records[identity.id]?.live, true)

        let leftKey = try await reopened.leave(now: 300)
        XCTAssertNotNil(leftKey)
        XCTAssertEqual(try GroupStore(disk: disk).load().records[identity.id]?.live, false)
    }

    private func introduction(_ list: DeviceList, identity: PhoneIdentity, since: Int64, at: Int64) throws -> CloudIntroduction {
        let body = try XCTUnwrap(CloudIntroduction.encode(list.wire, identity: identity, since: since, at: at))
        let key = CloudIntroduction.prefix + identity.id + "/" + CloudWire.id() + ".json"
        return try XCTUnwrap(CloudIntroduction(key: key, body: body, now: at))
    }
}
