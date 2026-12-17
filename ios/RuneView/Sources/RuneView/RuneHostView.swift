#if os(iOS) && canImport(SwiftUI)
import Foundation
import SwiftUI
import UIKit

/// SwiftUI view embedding a `CAMetalLayer`-backed `RuneView` created by an app-supplied Rust C
/// factory (such as `ios_hello_create_view`).
///
/// Automatically pauses rendering when `scenePhase` moves to `.background` and resumes on `.active`.
/// The underlying `RuneView` observes UIKit software-keyboard notifications directly to animate
/// `Cx::keyboard_inset()`.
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

private struct RuneViewRepresentable: UIViewRepresentable {
    let factory: RuneHostView.ViewFactory
    let handle: RuneViewHandle
    let isActive: Bool

    final class Coordinator {
        let handle: RuneViewHandle

        init(handle: RuneViewHandle) {
            self.handle = handle
        }
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(handle: handle)
    }

    func makeUIView(context: Context) -> UIView {
        guard let raw = factory() else {
            assertionFailure("RuneHostView factory returned nil")
            return UIView()
        }
        let runeView = Unmanaged<UIView>.fromOpaque(raw).takeRetainedValue()
        handle.attach(runeView)
        if !isActive {
            handle.pause()
        }
        return runeView
    }

    func updateUIView(_ uiView: UIView, context: Context) {
        if isActive {
            handle.resume()
        } else {
            handle.pause()
        }
    }

    static func dismantleUIView(_ uiView: UIView, coordinator: Coordinator) {
        coordinator.handle.pause()
        coordinator.handle.detach()
    }
}
#endif
