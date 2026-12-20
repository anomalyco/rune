import XCTest
@testable import RuneView

final class RuneHostLifecycleTests: XCTestCase {
    func testForegroundMountAndRepeatedActiveAreNoOps() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertNil(lifecycle.viewWillAppear())
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertTrue(lifecycle.isViewLoaded)
        XCTAssertTrue(lifecycle.isAppeared)
        XCTAssertTrue(lifecycle.isSceneActive)
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testBackgroundTransitionsDeduplicatePauseAndResume() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertNil(lifecycle.viewWillAppear())

        XCTAssertEqual(lifecycle.setSceneActive(false), .pause)
        XCTAssertNil(lifecycle.setSceneActive(false))
        XCTAssertTrue(lifecycle.isPaused)

        XCTAssertEqual(lifecycle.setSceneActive(true), .resume)
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testColdLaunchInBackgroundPausesOnLoadAndResumesWhenActive() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.setSceneActive(false))
        XCTAssertEqual(lifecycle.viewDidLoad(), .pause)
        XCTAssertNil(lifecycle.viewWillAppear())
        XCTAssertTrue(lifecycle.isPaused)

        XCTAssertEqual(lifecycle.setSceneActive(true), .resume)
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testSceneDeactivatedBetweenLoadAndAppear() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertEqual(lifecycle.setSceneActive(false), .pause)
        XCTAssertNil(lifecycle.viewWillAppear())
        XCTAssertEqual(lifecycle.setSceneActive(true), .resume)
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testSceneReactivatedBeforeAppearWaitsForAppear() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertEqual(lifecycle.setSceneActive(false), .pause)
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertTrue(lifecycle.isPaused)
        XCTAssertEqual(lifecycle.viewWillAppear(), .resume)
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testOffScreenNavigationSuppressesScenePhaseTransitions() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertNil(lifecycle.viewWillAppear())

        XCTAssertEqual(lifecycle.viewDidDisappear(), .pause)
        XCTAssertNil(lifecycle.setSceneActive(false))
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertTrue(lifecycle.isPaused)

        XCTAssertEqual(lifecycle.viewWillAppear(), .resume)
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testRepeatedViewWillAppearDoesNotDoubleResume() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertNil(lifecycle.viewWillAppear())
        XCTAssertNil(lifecycle.viewWillAppear())
        XCTAssertFalse(lifecycle.isPaused)
    }

    func testDisappearThenDismantleDoesNotDoublePause() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertNil(lifecycle.viewWillAppear())

        XCTAssertEqual(lifecycle.viewDidDisappear(), .pause)
        XCTAssertNil(lifecycle.dismantle())
        XCTAssertFalse(lifecycle.isViewLoaded)
        XCTAssertFalse(lifecycle.isAppeared)
        XCTAssertNil(lifecycle.setSceneActive(false))
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertNil(lifecycle.viewWillAppear())
    }

    func testDismantleThenDisappearDoesNotDoublePause() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.viewDidLoad())
        XCTAssertNil(lifecycle.viewWillAppear())

        XCTAssertEqual(lifecycle.dismantle(), .pause)
        XCTAssertNil(lifecycle.viewDidDisappear())
        XCTAssertNil(lifecycle.dismantle())
        XCTAssertFalse(lifecycle.isViewLoaded)
        XCTAssertFalse(lifecycle.isAppeared)
        XCTAssertNil(lifecycle.setSceneActive(false))
        XCTAssertNil(lifecycle.setSceneActive(true))
    }

    func testLoadViewFailureIgnoresAllLifecycleEvents() {
        var lifecycle = RuneHostLifecycle()
        XCTAssertNil(lifecycle.setSceneActive(false))
        XCTAssertNil(lifecycle.viewWillAppear())
        XCTAssertNil(lifecycle.setSceneActive(true))
        XCTAssertNil(lifecycle.viewDidDisappear())
        XCTAssertNil(lifecycle.dismantle())
        XCTAssertFalse(lifecycle.isViewLoaded)
        XCTAssertFalse(lifecycle.isPaused)
    }
}
