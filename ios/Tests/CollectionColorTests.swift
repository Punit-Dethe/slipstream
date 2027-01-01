import XCTest
@testable import Slipstream

final class CollectionColorTests: XCTestCase {
    private func liftedHex(_ hex: String) -> String {
        guard let (r, g, b) = parseCollectionHexRGB(hex) else {
            XCTFail("Invalid hex: \(hex)")
            return ""
        }
        let (nr, ng, nb) = liftCollectionRGB(r, g, b)
        return String(format: "#%02X%02X%02X", Int((nr * 255.0).rounded()), Int((ng * 255.0).rounded()), Int((nb * 255.0).rounded()))
    }

    func testLiftsDarkCollectionPaletteColorsWithSameHue() {
        let cases: [(String, String)] = [
            ("#1A2B45", "#719AD8"), // Navy
            ("#3E1D24", "#CD7B8C"), // Wine
            ("#1B3328", "#80C7A6"), // Pine
            ("#18353B", "#73C3D4"), // Teal
            ("#262F3D", "#859EC4"), // Slate
            ("#282442", "#8D84C6"), // Indigo
            ("#3D2433", "#C485AB"), // Rose
            ("#40271E", "#CD917B"), // Terracotta
            ("#3A2E1B", "#CDAD7A"), // Ochre
            ("#2B3321", "#A7C484"), // Olive
        ]
        for (stored, expected) in cases {
            XCTAssertEqual(liftedHex(stored), expected, "Mismatch for \(stored)")
        }
    }

    func testEveryPaletteColorIsDeepEnoughForAWhitePage() {
        for hex in ["#1A2B45", "#3E1D24", "#1B3328", "#18353B", "#262F3D", "#282442", "#3D2433", "#40271E", "#3A2E1B", "#2B3321"] {
            guard let (r, g, b) = parseCollectionHexRGB(hex) else { return XCTFail(hex) }
            let (lr, lg, lb) = deepenCollectionRGB(r, g, b)
            XCTAssertLessThan((max(lr, max(lg, lb)) + min(lr, min(lg, lb))) / 2, 0.47, hex)
            XCTAssertGreaterThan(max(lr, max(lg, lb)), 0.4, "\(hex) is still a color")
        }
    }

    func testLeavesAlreadyBrightColorsUnchanged() {
        for hex in ["#0A84FF", "#30D158", "#FF9F0A", "#FF375F"] {
            XCTAssertEqual(liftedHex(hex), hex)
        }
    }

    func testLiftsDarkNeutralGrayWithoutAddingSaturation() {
        XCTAssertEqual(liftedHex("#222222"), "#A3A3A3")
        XCTAssertEqual(liftedHex("#000000"), "#9E9E9E")
    }

    func testReturnsNilForMissingOrInvalidColor() {
        XCTAssertNil(collectionDisplayColor(nil))
        XCTAssertNil(collectionDisplayColor(""))
        XCTAssertNil(collectionDisplayColor("not-a-color"))
    }
}
