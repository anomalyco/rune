/// Pure lifecycle state machine coordinating `RuneViewController` appearance callbacks and SwiftUI
/// `scenePhase` updates so `RuneView` receives deduplicated pause and resume transitions.
///
/// Kept free of UIKit imports so `swift test` runs it directly on macOS hosts as well as iOS.
internal struct RuneHostLifecycle: Equatable, Sendable {
    internal enum Action: Equatable, Sendable {
        case pause
        case resume
    }

    private(set) var isViewLoaded = false
    private(set) var isAppeared = false
    private(set) var isSceneActive = true
    private(set) var isPaused = false

    mutating func viewDidLoad() -> Action? {
        isViewLoaded = true
        isPaused = false
        if !isSceneActive {
            isPaused = true
            return .pause
        }
        return nil
    }

    mutating func viewWillAppear() -> Action? {
        isAppeared = true
        guard isViewLoaded, isSceneActive, isPaused else { return nil }
        isPaused = false
        return .resume
    }

    mutating func viewDidDisappear() -> Action? {
        isAppeared = false
        guard isViewLoaded, !isPaused else { return nil }
        isPaused = true
        return .pause
    }

    mutating func setSceneActive(_ active: Bool) -> Action? {
        guard isSceneActive != active else { return nil }
        isSceneActive = active
        guard isViewLoaded else { return nil }
        if active {
            guard isAppeared, isPaused else { return nil }
            isPaused = false
            return .resume
        } else {
            guard !isPaused else { return nil }
            isPaused = true
            return .pause
        }
    }

    mutating func dismantle() -> Action? {
        let shouldPause = isViewLoaded && !isPaused
        isViewLoaded = false
        isAppeared = false
        if shouldPause {
            isPaused = true
            return .pause
        }
        return nil
    }
}
