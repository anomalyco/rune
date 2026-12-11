#if os(iOS)
import CRuneView
import Foundation
import UIKit

/// UIKit view controller hosting a `CAMetalLayer`-backed `RuneView` created by an app-supplied
/// Rust C factory (such as `ios_hello_create_view`).
@MainActor
public final class RuneViewController: UIViewController {
    /// Closure returning a +1 retained `RuneView *` (`UIView *`) created via `rune::ios::view` or
    /// `rune::ios::view_app`.
    public typealias ViewFactory = () -> UnsafeMutableRawPointer?

    /// Handle for waking, pausing, resuming, or updating keyboard insets from Swift.
    public let handle: RuneViewHandle

    private let factory: ViewFactory
    private var keyboardObservers: [NSObjectProtocol] = []
    private var systemChrome = RuneIosSystemChrome(
        orientation_mask: 0,
        has_orientations: false,
        status_bar_hidden: false,
        status_bar_style: 0,
        home_indicator_auto_hidden: false,
        deferred_system_gesture_edges: 0
    )

    public init(factory: @escaping ViewFactory, handle: RuneViewHandle = RuneViewHandle()) {
        self.factory = factory
        self.handle = handle
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    public required init?(coder: NSCoder) {
        fatalError("RuneViewController must be initialized in code with a Rune view factory")
    }

    deinit {
        for observer in keyboardObservers {
            NotificationCenter.default.removeObserver(observer)
        }
    }

    public override var supportedInterfaceOrientations: UIInterfaceOrientationMask {
        if systemChrome.has_orientations && systemChrome.orientation_mask != 0 {
            return UIInterfaceOrientationMask(rawValue: UInt(systemChrome.orientation_mask))
        }
        return super.supportedInterfaceOrientations
    }

    public override var prefersStatusBarHidden: Bool {
        systemChrome.status_bar_hidden
    }

    public override var preferredStatusBarStyle: UIStatusBarStyle {
        UIStatusBarStyle(rawValue: Int(systemChrome.status_bar_style)) ?? .default
    }

    public override var prefersHomeIndicatorAutoHidden: Bool {
        systemChrome.home_indicator_auto_hidden
    }

    public override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge {
        UIRectEdge(rawValue: UInt(systemChrome.deferred_system_gesture_edges))
    }

    public override func loadView() {
        guard let raw = factory() else {
            assertionFailure("RuneViewController factory returned nil")
            self.view = UIView()
            return
        }
        let runeView = Unmanaged<UIView>.fromOpaque(raw).takeRetainedValue()
        handle.attach(runeView)
        self.view = runeView
        syncSystemChrome(notifyUIKit: false)
    }

    public override func viewDidLoad() {
        super.viewDidLoad()
        installKeyboardObservers()
    }

    public override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        handle.resume()
    }

    public override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        handle.pause()
    }

    public override func didReceiveMemoryWarning() {
        super.didReceiveMemoryWarning()
        handle.memoryWarning()
    }

    @objc internal func runeSystemChromeDidChange() {
        syncSystemChrome(notifyUIKit: true)
    }

    private func syncSystemChrome(notifyUIKit: Bool) {
        guard isViewLoaded else { return }
        let raw = Unmanaged.passUnretained(view).toOpaque()
        let next = rune_ios_view_system_chrome(raw)
        let prev = systemChrome
        let orientationsChanged = prev.has_orientations != next.has_orientations
            || prev.orientation_mask != next.orientation_mask
        let statusBarChanged = prev.status_bar_hidden != next.status_bar_hidden
            || prev.status_bar_style != next.status_bar_style
        let homeIndicatorChanged =
            prev.home_indicator_auto_hidden != next.home_indicator_auto_hidden
        let deferredEdgesChanged =
            prev.deferred_system_gesture_edges != next.deferred_system_gesture_edges
        systemChrome = next
        guard notifyUIKit else { return }
        if statusBarChanged {
            setNeedsStatusBarAppearanceUpdate()
        }
        if homeIndicatorChanged {
            setNeedsUpdateOfHomeIndicatorAutoHidden()
        }
        if deferredEdgesChanged {
            setNeedsUpdateOfScreenEdgesDeferringSystemGestures()
        }
        if orientationsChanged {
            if #available(iOS 16.0, *) {
                setNeedsUpdateOfSupportedInterfaceOrientations()
            } else {
                UIViewController.attemptRotationToDeviceOrientation()
            }
        }
    }

    private func installKeyboardObservers() {
        let center = NotificationCenter.default
        let changeObserver = center.addObserver(
            forName: UIResponder.keyboardWillChangeFrameNotification,
            object: nil,
            queue: .main
        ) { [weak self] notification in
            Task { @MainActor [weak self] in
                self?.updateKeyboardOverlap(from: notification)
            }
        }
        let hideObserver = center.addObserver(
            forName: UIResponder.keyboardWillHideNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handle.setKeyboardInset(0)
            }
        }
        keyboardObservers = [changeObserver, hideObserver]
    }

    private func updateKeyboardOverlap(from notification: Notification) {
        guard
            let window = view.window,
            let endFrame = notification.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect
        else {
            handle.setKeyboardInset(0)
            return
        }
        let frameInWindow = view.convert(view.bounds, to: window)
        let frameInScreen = window.convert(frameInWindow, to: nil)
        let overlap = RuneKeyboardInset.overlapPoints(
            viewFrameInScreen: frameInScreen,
            keyboardEndFrame: endFrame
        )
        handle.setKeyboardInset(overlap)
    }
}
#endif