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

    private func introduction(_ list: DeviceList, identity: PhoneIdentity, since: Int64, at: Int64) throws -> CloudIntroduction {
        let body = try XCTUnwrap(CloudIntroduction.encode(list.wire, identity: identity, since: since, at: at))
        let key = CloudIntroduction.prefix + identity.id + "/" + CloudWire.id() + ".json"
        return try XCTUnwrap(CloudIntroduction(key: key, body: body, now: at))
    }
}
