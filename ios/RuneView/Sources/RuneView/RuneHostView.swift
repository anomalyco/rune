#if os(iOS) && canImport(SwiftUI)
import Foundation
import SwiftUI
import UIKit

/// SwiftUI view embedding a `CAMetalLayer`-backed `RuneView` through `RuneViewController`,
/// created by an app-supplied Rust C factory (such as `ios_hello_create_view`).
///
/// Hosting `RuneViewController` forwards UIKit memory warnings and per-screen system-chrome
/// updates. `scenePhase` transitions are deduplicated so rendering pauses in `.background` and
/// resumes when leaving `.background` while visible. The underlying `RuneView` observes UIKit
/// software-keyboard notifications directly to animate `Cx::keyboard_inset()`.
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
        RuneViewRepresentable(
            factory: factory,
            handle: handle,
            isActive: scenePhase != .background
        )
    }
}

private struct RuneViewRepresentable: UIViewControllerRepresentable {
    let factory: RuneHostView.ViewFactory
    let handle: RuneViewHandle
    let isActive: Bool

    final class Coordinator {
        var lastIsActive: Bool?
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeUIViewController(context: Context) -> RuneViewController {
        context.coordinator.lastIsActive = isActive
        let controller = RuneViewController(factory: factory, handle: handle)
        controller.setSceneActive(isActive)
        return controller
    }

    func updateUIViewController(_ uiViewController: RuneViewController, context: Context) {
        guard context.coordinator.lastIsActive != isActive else { return }
        context.coordinator.lastIsActive = isActive
        uiViewController.setSceneActive(isActive)
    }

    static func dismantleUIViewController(
        _ uiViewController: RuneViewController,
        coordinator: Coordinator
    ) {
        uiViewController.dismantle()
    }
}
#endif
