import XCTest
@testable import RuneView

final class HostActiveStateTests: XCTestCase {
    func testForegroundMountDoesNotFireRedundantTransitionsOnRepeatedUpdates() {
        var tracker = RuneHostActiveStateTracker()
        XCTAssertNil(tracker.mount(isActive: true))
        XCTAssertEqual(tracker.lastIsActive, true)
        XCTAssertNil(tracker.update(isActive: true))
        XCTAssertNil(tracker.update(isActive: true))
    }

    func testBackgroundAndForegroundTransitionsFireOnceEach() {
        var tracker = RuneHostActiveStateTracker()
        XCTAssertNil(tracker.mount(isActive: true))

        XCTAssertEqual(tracker.update(isActive: false), .some(.pause))
        XCTAssertEqual(tracker.lastIsActive, false)
        XCTAssertNil(tracker.update(isActive: false))
        XCTAssertNil(tracker.update(isActive: false))

        XCTAssertEqual(tracker.update(isActive: true), .some(.resume))
        XCTAssertEqual(tracker.lastIsActive, true)
        XCTAssertNil(tracker.update(isActive: true))
        XCTAssertNil(tracker.update(isActive: true))
    }

    func testBackgroundMountPausesOnceAndDeduplicatesUntilForegrounded() {
        var tracker = RuneHostActiveStateTracker()
        XCTAssertEqual(tracker.mount(isActive: false), .some(.pause))
        XCTAssertEqual(tracker.lastIsActive, false)
        XCTAssertNil(tracker.update(isActive: false))
        XCTAssertNil(tracker.update(isActive: false))

        XCTAssertEqual(tracker.update(isActive: true), .some(.resume))
        XCTAssertNil(tracker.update(isActive: true))
    }

    func testDismantlePausesOnlyWhenNotAlreadyInactive() {
        var activeTracker = RuneHostActiveStateTracker()
        XCTAssertNil(activeTracker.mount(isActive: true))
        XCTAssertEqual(activeTracker.dismantle(), .some(.pause))
        XCTAssertEqual(activeTracker.lastIsActive, false)
        XCTAssertNil(activeTracker.dismantle())

        var backgroundTracker = RuneHostActiveStateTracker()
        XCTAssertEqual(backgroundTracker.mount(isActive: false), .some(.pause))
        XCTAssertNil(backgroundTracker.dismantle())
    }

    func testUpdateBeforeMountTracksTransitionCleanly() {
        var activeTracker = RuneHostActiveStateTracker()
        XCTAssertEqual(activeTracker.update(isActive: true), .some(.resume))
        XCTAssertNil(activeTracker.update(isActive: true))

        var inactiveTracker = RuneHostActiveStateTracker()
        XCTAssertEqual(inactiveTracker.update(isActive: false), .some(.pause))
        XCTAssertNil(inactiveTracker.update(isActive: false))
    }
}
