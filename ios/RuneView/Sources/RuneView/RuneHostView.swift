#if os(iOS) && canImport(SwiftUI)
import Foundation
import SwiftUI
import UIKit

/// SwiftUI view embedding a `RuneViewController` (hosting a `CAMetalLayer`-backed `RuneView`
/// created by an app-supplied Rust C factory such as `ios_hello_create_view`).
///
/// Hosting `RuneViewController` via `UIViewControllerRepresentable` keeps UIKit memory-warning
/// forwarding and per-screen system-chrome updates (`supportedInterfaceOrientations`, status bar,
/// home indicator, deferred system-gesture edges) wired up. Rendering pauses when `scenePhase`
/// transitions to `.background` and resumes when returning to the foreground, deduplicated across
/// SwiftUI view updates. The underlying `RuneView` observes UIKit software-keyboard notifications
/// directly to animate `Cx::keyboard_inset()`.
public struct RuneHostView: View {
    public typealias ViewFactory = () -> UnsafeMutableRawPointer?

    @Environment(\.scenePhase) private var scenePhase

    private let factory: ViewFactory
    private let handle: RuneViewHandle

    public init(factory: @escaping ViewFactory, handle: RuneViewHandle = RuneViewHandle()) {
        self.factory = factory
        self.handle = handle
    }

    public var body: some View {
        RuneViewControllerRepresentable(
            factory: factory,
            handle: handle,
            isActive: scenePhase != .background
        )
    }
}

private struct RuneViewControllerRepresentable: UIViewControllerRepresentable {
    let factory: RuneHostView.ViewFactory
    let handle: RuneViewHandle
    let isActive: Bool

    final class Coordinator {
        let handle: RuneViewHandle
        var activeState = RuneHostActiveStateTracker()

        init(handle: RuneViewHandle) {
            self.handle = handle
        }
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(handle: handle)
    }

    func makeUIViewController(context: Context) -> RuneViewController {
        let controller = RuneViewController(factory: factory, handle: context.coordinator.handle)
        controller.isSceneActive = isActive
        controller.loadViewIfNeeded()
        if context.coordinator.activeState.mount(isActive: isActive) == .some(.pause) {
            controller.handle.pause()
        }
        return controller
    }

    func updateUIViewController(_ uiViewController: RuneViewController, context: Context) {
        uiViewController.isSceneActive = isActive
        switch context.coordinator.activeState.update(isActive: isActive) {
        case .some(.resume):
            uiViewController.handle.resume()
        case .some(.pause):
            uiViewController.handle.pause()
        case .none:
            break
        }
    }

    static func dismantleUIViewController(
        _ uiViewController: RuneViewController,
        coordinator: Coordinator
    ) {
        if coordinator.activeState.dismantle() == .some(.pause) {
            coordinator.handle.pause()
        }
        coordinator.handle.detach()
    }
}
#endif
