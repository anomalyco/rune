use std::path::Path;
use std::time::Duration;

use rune::{Env, Runtime};

use super::*;
use crate::{Data, Script, Sources};

#[test]
fn watched_path_includes_ts_and_skips_d_ts() {
    assert!(is_watched_path(Path::new("init.js")));
    assert!(is_watched_path(Path::new("init.ts")));
    assert!(is_watched_path(Path::new("views/row.ts")));
    assert!(is_watched_path(Path::new("data.json")));
    assert!(!is_watched_path(Path::new("types.d.ts")));
    assert!(!is_watched_path(Path::new("README.md")));
}

#[test]
fn watch_debounces_multi_file_ts_saves_into_single_reload() {
    let dir = std::env::temp_dir().join(format!(
        "rune-psychoscript-watch-debounce-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("a.ts"), "export const a: number = 1;\n").expect("write a");
    std::fs::write(dir.join("b.ts"), "export const b: number = 2;\n").expect("write b");
    std::fs::write(
        dir.join("init.ts"),
        "import { a } from './a';\nimport { b } from './b';\nexport default { sum(): number { return a + b; } };\n",
    )
    .expect("write init");

    let sources = Sources::from_dir(&dir).expect("from_dir");
    let script = Script::new("watch-debounce", sources);
    assert_eq!(script.query("sum", []).expect("initial"), Data::from(3));
    script.watch(&dir).expect("watch");
    // Give the OS watcher a brief moment to register.
    std::thread::sleep(Duration::from_millis(60));

    // Burst-write two `.ts` files back-to-back within the 40 ms debounce window.
    std::fs::write(dir.join("a.ts"), "export const a: number = 10;\n").expect("write a2");
    std::thread::sleep(Duration::from_millis(5));
    std::fs::write(dir.join("b.ts"), "export const b: number = 20;\n").expect("write b2");

    let mut rt = Runtime::new(
        script,
        |_s, _cx| rune::el(),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    let start = rune::time::now();
    while start.elapsed() < Duration::from_secs(3) {
        rt.frame(0.016);
        if rt.state.metrics().reloads > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    assert_eq!(
        rt.state.query("sum", []).expect("after reload"),
        Data::from(30)
    );
    assert_eq!(
        rt.state.metrics().reloads,
        1,
        "burst of two saves within 40 ms should coalesce into a single reload"
    );

    // Writing a `.d.ts` file must NOT trigger a reload.
    std::fs::write(dir.join("types.d.ts"), "export type Ignored = number;\n").expect("write d.ts");
    std::thread::sleep(Duration::from_millis(120));
    rt.frame(0.12);
    assert_eq!(
        rt.state.metrics().reloads,
        1,
        ".d.ts must not trigger reload"
    );

    drop(rt);
    std::fs::remove_dir_all(&dir).ok();
}
