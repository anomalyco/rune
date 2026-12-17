//! OS-specific `JsonEncode` / `JsonDecode` implementations for Linux, macOS, and Windows receipts.

#![forbid(unsafe_code)]

#[cfg(all(target_os = "linux", feature = "in-app"))]
mod linux_codecs {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::linux::receipt::{ApplyFailure, InstalledLinux, StagedKind, StagedLinux};
    use crate::linux::unpacked::InstallReceipt;

    use super::super::{JsonDecode, JsonEncode, Obj, field, field_opt, field_slice, jerr};

    impl JsonEncode for StagedKind {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            let s = match self {
                Self::AppImage => "appimage",
                Self::Unpacked => "unpacked",
            };
            w.str(s).map_err(jerr)
        }
    }

    impl JsonDecode for StagedKind {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            match node.as_str() {
                Some("appimage") => Ok(Self::AppImage),
                Some("unpacked") => Ok(Self::Unpacked),
                Some(other) => Err(format!("unknown StagedKind '{other}'")),
                None => Err("expected StagedKind string".to_owned()),
            }
        }
    }

    impl JsonEncode for StagedLinux {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "kind", &self.kind)?;
            field(w, "version", &self.version)?;
            field(w, "sha256", &self.sha256)?;
            field(w, "dir", &self.dir)?;
            field(w, "payload", &self.payload)?;
            field_opt(w, "root", &self.root)?;
            field_opt(w, "channel", &self.channel)?;
            field(w, "dev", &self.dev)?;
            field(w, "ino", &self.ino)?;
            field(w, "size", &self.size)?;
            field(w, "ctime_nsec", &self.ctime_nsec)?;
            field(w, "needs_extract_and_run", &self.needs_extract_and_run)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for StagedLinux {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "StagedLinux")?;
            Ok(Self {
                kind: obj.def("kind")?,
                version: obj.req("version")?,
                sha256: obj.req("sha256")?,
                dir: obj.req("dir")?,
                payload: obj.req("payload")?,
                root: obj.opt("root")?,
                channel: obj.opt("channel")?,
                dev: obj.req("dev")?,
                ino: obj.req("ino")?,
                size: obj.req("size")?,
                ctime_nsec: obj.req("ctime_nsec")?,
                needs_extract_and_run: obj.def("needs_extract_and_run")?,
            })
        }
    }

    impl JsonEncode for InstalledLinux {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field(w, "sha256", &self.sha256)?;
            field(w, "dev", &self.dev)?;
            field(w, "ino", &self.ino)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for InstalledLinux {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "InstalledLinux")?;
            Ok(Self {
                version: obj.req("version")?,
                sha256: obj.req("sha256")?,
                dev: obj.req("dev")?,
                ino: obj.req("ino")?,
            })
        }
    }

    impl JsonEncode for ApplyFailure {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field_opt(w, "digest", &self.digest)?;
            field(w, "kind", &self.kind)?;
            field(w, "message", &self.message)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for ApplyFailure {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "ApplyFailure")?;
            Ok(Self {
                version: obj.req("version")?,
                digest: obj.opt("digest")?,
                kind: obj.def("kind")?,
                message: obj.req("message")?,
            })
        }
    }

    impl JsonEncode for InstallReceipt {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "schema", &self.schema)?;
            field(w, "channel", &self.channel)?;
            field(w, "installed_at", &self.installed_at)?;
            field(w, "xdg_registered", &self.xdg_registered)?;
            field_slice(w, "installed_icons", &self.installed_icons)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for InstallReceipt {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "InstallReceipt")?;
            Ok(Self {
                schema: obj.req("schema")?,
                channel: obj.req("channel")?,
                installed_at: obj.req("installed_at")?,
                xdg_registered: obj.req("xdg_registered")?,
                installed_icons: obj.def("installed_icons")?,
            })
        }
    }
}

#[cfg(all(target_os = "macos", feature = "in-app"))]
mod macos_codecs {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::macos::receipt::{ApplyError, InstalledBundle, StagedBundle};

    use super::super::{JsonDecode, JsonEncode, Obj, field, field_opt, jerr};

    impl JsonEncode for InstalledBundle {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field(w, "sha256", &self.sha256)?;
            field(w, "dev", &self.dev)?;
            field(w, "ino", &self.ino)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for InstalledBundle {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "InstalledBundle")?;
            Ok(Self {
                version: obj.req("version")?,
                sha256: obj.req("sha256")?,
                dev: obj.req("dev")?,
                ino: obj.req("ino")?,
            })
        }
    }

    impl JsonEncode for StagedBundle {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field(w, "sha256", &self.sha256)?;
            field(w, "dir", &self.dir)?;
            field_opt(w, "root", &self.root)?;
            field_opt(w, "channel", &self.channel)?;
            field(w, "exe_dev", &self.exe_dev)?;
            field(w, "exe_ino", &self.exe_ino)?;
            field(w, "exe_size", &self.exe_size)?;
            field(w, "exe_ctime_nsec", &self.exe_ctime_nsec)?;
            field(w, "app_dev", &self.app_dev)?;
            field(w, "app_ino", &self.app_ino)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for StagedBundle {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "StagedBundle")?;
            Ok(Self {
                version: obj.req("version")?,
                sha256: obj.req("sha256")?,
                dir: obj.req("dir")?,
                root: obj.opt("root")?,
                channel: obj.opt("channel")?,
                exe_dev: obj.req("exe_dev")?,
                exe_ino: obj.req("exe_ino")?,
                exe_size: obj.def("exe_size")?,
                exe_ctime_nsec: obj.def("exe_ctime_nsec")?,
                app_dev: obj.def("app_dev")?,
                app_ino: obj.def("app_ino")?,
            })
        }
    }

    impl JsonEncode for ApplyError {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field_opt(w, "digest", &self.digest)?;
            field(w, "kind", &self.kind)?;
            field(w, "message", &self.message)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for ApplyError {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "ApplyError")?;
            Ok(Self {
                version: obj.req("version")?,
                digest: obj.opt("digest")?,
                kind: obj.def("kind")?,
                message: obj.req("message")?,
            })
        }
    }
}

#[cfg(all(windows, feature = "in-app"))]
mod windows_codecs {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::windows::bundle::BundleId;
    use crate::windows::receipt::{ApplyFailure, Release};

    use super::super::{JsonDecode, JsonEncode, Obj, field, field_opt, jerr};

    impl JsonEncode for BundleId {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "file_id", &self.file_id)?;
            field(w, "exe_len", &self.exe_len)?;
            field(w, "exe_sha256", &self.exe_sha256)?;
            field_opt(w, "dll_len", &self.dll_len)?;
            field_opt(w, "dll_sha256", &self.dll_sha256)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for BundleId {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "BundleId")?;
            Ok(Self {
                file_id: obj.opt("file_id")?,
                exe_len: obj.def("exe_len")?,
                exe_sha256: obj.def("exe_sha256")?,
                dll_len: obj.opt("dll_len")?,
                dll_sha256: obj.opt("dll_sha256")?,
            })
        }
    }

    impl JsonEncode for Release {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field(w, "sha256", &self.sha256)?;
            field(w, "bundle", &self.bundle)?;
            field_opt(w, "dir", &self.dir)?;
            field_opt(w, "channel", &self.channel)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for Release {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "Release")?;
            Ok(Self {
                version: obj.req("version")?,
                sha256: obj.req("sha256")?,
                bundle: obj.req("bundle")?,
                dir: obj.opt("dir")?,
                channel: obj.opt("channel")?,
            })
        }
    }

    impl JsonEncode for ApplyFailure {
        fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field_opt(w, "digest", &self.digest)?;
            field(w, "kind", &self.kind)?;
            field(w, "error", &self.error)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for ApplyFailure {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "ApplyFailure")?;
            Ok(Self {
                version: obj.req("version")?,
                digest: obj.opt("digest")?,
                kind: obj.def("kind")?,
                error: obj.req("error")?,
            })
        }
    }
}
