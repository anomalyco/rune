# ios-hello

Minimal iOS Rune app demonstrating both standalone `rune::run` launch and SwiftUI / UIKit embedding via `rune::ios::view_app`.

## Desktop preview

```sh
cargo run -p ios-hello
```

## Building the iOS static library (macOS + Xcode)

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
cargo build -p ios-hello --target aarch64-apple-ios-sim --lib --release
```

Link `target/aarch64-apple-ios-sim/release/libios_hello.a` alongside `UIKit`, `QuartzCore`, `Metal`, `CoreText`, and `CoreFoundation` in your Xcode target and include `include/RuneView.h` in your bridging header.

## SwiftUI `UIViewRepresentable` example

```swift
import SwiftUI
import UIKit

struct RuneHelloView: UIViewRepresentable {
    func makeUIView(context: Context) -> UIView {
        let raw = ios_hello_create_view()!
        return Unmanaged<UIView>.fromOpaque(raw).takeRetainedValue()
    }

    func updateUIView(_ uiView: UIView, context: Context) {}
}
```
