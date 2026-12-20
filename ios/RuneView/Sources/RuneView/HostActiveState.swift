/// Lifecycle action emitted when `RuneHostView`'s active state changes.
internal enum RuneHostActiveTransition: Equatable, Sendable {
    case pause
    case resume
}

/// Pure transition tracker that deduplicates SwiftUI `scenePhase` active-state updates for
/// `RuneHostView` so repeated SwiftUI view updates do not fire redundant `pause()` / `resume()`
/// calls.
internal struct RuneHostActiveStateTracker: Equatable, Sendable {
    internal private(set) var lastIsActive: Bool?

    internal init(initialIsActive: Bool? = nil) {
        self.lastIsActive = initialIsActive
    }

    /// Records the initial active state when the hosted `RuneViewController` is created.
    /// Returns `.pause` when mounted while backgrounded (`isActive == false`), and `nil` when
    /// mounted active (`isActive == true`, where `RuneViewController.viewWillAppear` resumes).
    internal mutating func mount(isActive: Bool) -> RuneHostActiveTransition? {
        lastIsActive = isActive
        return isActive ? nil : .pause
    }

    /// Evaluates a subsequent `scenePhase` active-state update, returning a transition only when
    /// `isActive` differs from `lastIsActive`.
    internal mutating func update(isActive: Bool) -> RuneHostActiveTransition? {
        guard lastIsActive != isActive else {
            return nil
        }
        lastIsActive = isActive
        return isActive ? .resume : .pause
    }

    /// Evaluates teardown when the SwiftUI representable is dismantled, returning `.pause` only
    /// when the host was not already recorded as inactive.
    internal mutating func dismantle() -> RuneHostActiveTransition? {
        guard lastIsActive != false else {
            return nil
        }
        lastIsActive = false
        return .pause
    }
}
