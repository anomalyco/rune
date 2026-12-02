import CoreGraphics
import XCTest
@testable import RuneView

final class KeyboardInsetTests: XCTestCase {
    func testFullScreenViewReportsKeyboardHeight() {
        let viewFrame = CGRect(x: 0, y: 0, width: 393, height: 852)
        let keyboardFrame = CGRect(x: 0, y: 542, width: 393, height: 310)
        XCTAssertEqual(
            RuneKeyboardInset.overlapPoints(
                viewFrameInScreen: viewFrame,
                keyboardEndFrame: keyboardFrame
            ),
            310,
            accuracy: 0.001
        )
    }

    func testInsetViewReportsRemainingOverlap() {
        let viewFrame = CGRect(x: 0, y: 100, width: 393, height: 600)
        let keyboardFrame = CGRect(x: 0, y: 542, width: 393, height: 310)
        XCTAssertEqual(
            RuneKeyboardInset.overlapPoints(
                viewFrameInScreen: viewFrame,
                keyboardEndFrame: keyboardFrame
            ),
            158,
            accuracy: 0.001
        )
    }

    func testNonOverlappingKeyboardReturnsZero() {
        let viewFrame = CGRect(x: 0, y: 0, width: 393, height: 400)
        let keyboardFrame = CGRect(x: 0, y: 542, width: 393, height: 310)
        XCTAssertEqual(
            RuneKeyboardInset.overlapPoints(
                viewFrameInScreen: viewFrame,
                keyboardEndFrame: keyboardFrame
            ),
            0,
            accuracy: 0.001
        )
    }

    func testDismissedOffscreenKeyboardReturnsZero() {
        let viewFrame = CGRect(x: 0, y: 0, width: 393, height: 852)
        let keyboardFrame = CGRect(x: 0, y: 852, width: 393, height: 310)
        XCTAssertEqual(
            RuneKeyboardInset.overlapPoints(
                viewFrameInScreen: viewFrame,
                keyboardEndFrame: keyboardFrame
            ),
            0,
            accuracy: 0.001
        )
    }

    func testZeroHeightViewReturnsZero() {
        let viewFrame = CGRect(x: 0, y: 0, width: 393, height: 0)
        let keyboardFrame = CGRect(x: 0, y: 542, width: 393, height: 310)
        XCTAssertEqual(
            RuneKeyboardInset.overlapPoints(
                viewFrameInScreen: viewFrame,
                keyboardEndFrame: keyboardFrame
            ),
            0,
            accuracy: 0.001
        )
    }
}
