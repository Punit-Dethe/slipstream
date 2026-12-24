import XCTest
@testable import Slipstream

final class SavedFilesTests: XCTestCase {
    private var root: URL!
    private var saved: SavedFiles!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let suite = "saved-files-tests"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defaults.removePersistentDomain(forName: suite)
        saved = SavedFiles(folder: root.appendingPathComponent("Files"), defaults: defaults)
    }

    override func tearDownWithError() throws { try FileManager.default.removeItem(at: root) }

    func testAnOpenedFileStaysOnceUntilTheUserDeletesIt() throws {
        let source = root.appendingPathComponent("blob")
        try Data("one".utf8).write(to: source)
        XCTAssertNil(saved.find("a"))
        let first = try saved.save(source, id: "a", name: "Plan.pdf")
        XCTAssertEqual(first.lastPathComponent, "Plan.pdf")
        XCTAssertEqual(try saved.save(source, id: "a", name: "Plan.pdf"), first)

        try FileManager.default.removeItem(at: source)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(saved.find("a"))), Data("one".utf8))

        try FileManager.default.removeItem(at: first)
        XCTAssertNil(saved.find("a"))
    }

    func testTwoFilesWithOneNameAreBothKept() throws {
        for id in ["a", "b"] {
            let source = root.appendingPathComponent(id)
            try Data(id.utf8).write(to: source)
            try saved.save(source, id: id, name: "Plan.pdf")
        }
        XCTAssertEqual(saved.find("b")?.lastPathComponent, "Plan 2.pdf")
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(saved.find("a"))), Data("a".utf8))
    }
}
