# ios-hello

Minimal iOS Rune app demonstrating both standalone `rune::run` launch and SwiftUI / UIKit embedding via `rune::ios::view_app`.

## Desktop preview

```sh
cargo run -p ios-hello
```

## Bundling for iOS Simulator (`scripts/ios-app`)

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/ios-app examples/ios-hello --target sim --install
```

Pass `--ipa` to also package a `.ipa` archive, or `--target device --sign "<identity>"` for device signing.

## Packaging `RuneView.xcframework` (`scripts/ios-lib`)

```sh
scripts/ios-lib examples/ios-hello --target sim --debug --out ios/RuneView
```

Then add the local Swift package at `ios/RuneView/` to your Xcode project and embed with `RuneHostView` (SwiftUI) or `RuneViewController` (UIKit):

```swift
import RuneView
import SwiftUI

struct ContentView: View {
    var body: some View {
        RuneHostView(factory: { ios_hello_create_view() })
            .ignoresSafeArea()
    }
}
```

See `IOS.md` for full setup, device signing, and ownership notes.
