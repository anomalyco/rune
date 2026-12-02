#if os(iOS)
import CRuneView
import Foundation
import UIKit

/// Thread-safe handle for driving a live embedded `RuneView` from Swift.
public final class RuneViewHandle: @unchecked Sendable {
    // Only read and written on the UIKit main queue.
    private weak var view: UIView?

    public init() {}

    @MainActor
    internal func attach(_ view: UIView) {
        self.view = view
    }

    @MainActor
    internal func detach() {
        self.view = nil
    }

    /// Requests a redraw on the attached `RuneView`. Safe to call from any thread.
    public func wake() {
        DispatchQueue.main.async { [weak self] in
            guard let view = self?.view else { return }
            let raw = Unmanaged.passUnretained(view).toOpaque()
            rune_ios_view_wake(raw)
        }
    }

    /// Pauses `CADisplayLink` rendering on the attached `RuneView`.
    @MainActor
    public func pause() {
        guard let view else { return }
        let raw = Unmanaged.passUnretained(view).toOpaque()
        rune_ios_view_pause(raw)
    }

    /// Resumes rendering on the attached `RuneView`.
    @MainActor
    public func resume() {
        guard let view else { return }
        let raw = Unmanaged.passUnretained(view).toOpaque()
        rune_ios_view_resume(raw)
    }

    /// Reports the bottom software-keyboard overlap height in points to `Cx::keyboard_inset()`.
    @MainActor
    public func setKeyboardInset(_ points: CGFloat) {
        guard let view else { return }
        let clamped = points.isFinite && points > 0 ? Float(points) : 0
        let raw = Unmanaged.passUnretained(view).toOpaque()
        rune_ios_view_set_keyboard_inset(raw, clamped)
    }

    /// Forwards a UIKit memory warning to trim Rune caches and invoke app memory-warning hooks.
    @MainActor
    public func memoryWarning() {
        guard let view else { return }
        let raw = Unmanaged.passUnretained(view).toOpaque()
        rune_ios_view_memory_warning(raw)
    }

    /// Triggers a status-bar-style scroll-to-top on the focused or primary scrollable list.
    @MainActor
    public func scrollToTop() {
        guard let view else { return }
        let raw = Unmanaged.passUnretained(view).toOpaque()
        rune_ios_view_scroll_to_top(raw)
    }

    /// Forwards an incoming URL (from `UIApplicationDelegate`, `UISceneDelegate`, or SwiftUI
    /// `.onOpenURL`) into Rune's `App::on_open_url` hook.
    @discardableResult
    public static func openURL(_ url: URL) -> Bool {
        openURLString(url.absoluteString)
    }

    /// Instance convenience forwarding to `RuneViewHandle.openURL(_:)`.
    @discardableResult
    public func openURL(_ url: URL) -> Bool {
        Self.openURL(url)
    }

    /// Forwards a raw URL string into Rune's `App::on_open_url` hook.
    @discardableResult
    public static func openURLString(_ urlString: String) -> Bool {
        urlString.withCString { cstr in
            rune_ios_open_url(cstr)
        }
    }
}
#endif
