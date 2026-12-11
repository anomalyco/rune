//! The language Desktop's diffs and file views colour a file as, from its name.

/// The Highlights language name for the file at `path` (`/` or `\` separated): the whole file
/// name (`Makefile`, `CMakeLists.txt`), else a two-part extension (`component.ts`), else the
/// extension, matched case-insensitively against Desktop's path table and Highlights' dedicated
/// language aliases (`.svg`, `.xsd`, `.cu`, `.c3`, `.zon`, `.gradle`, `.sbt`, `.edn`, ...),
/// falling back to `"auto"` (`Lang::AUTO`) for unrecognized code-like file extensions (`.blood`,
/// `.mojo`, `.odin`, `.lean`, `.prisma`, `.cue`, `.nu`, `.v`, `.kdl`, `.ron`, `.wit`, ...).
///
/// Returns `None` for extensionless or license prose files (`LICENSE`, `LICENSE.MIT`,
/// `COPYING.LESSER`, `README`, `AUTHORS`, `CHANGELOG`, `CODEOWNERS`), editor backups (`foo.rs~`),
/// dotfiles without a base name (`.gitignore`, `.env`), and plain-text, subtitle, mail, tabular,
/// lock, flat-config, or binary extensions (`.txt`, `.log`, `.srt`, `.vtt`, `.eml`, `.ps`, `.csv`,
/// `.tsv`, `.lock`, `.ini`, `.cfg`, `.conf`, ...).
pub fn lang_for_path(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(".env.")) {
        return None;
    }
    if let Some(found) = lookup_name(name) {
        return (!found.is_empty()).then_some(found);
    }
    let trimmed = name.strip_prefix('.').unwrap_or(name);
    let (stem, rest) = trimmed.split_once('.')?;
    if stem.is_empty() {
        return None;
    }
    if rest.contains('.')
        && let Some(found) = lookup_lower(rest)
        && !found.is_empty()
    {
        return Some(found);
    }
    let ext = rest.rsplit_once('.').map_or(rest, |(_, e)| e);
    match lookup_lower(ext) {
        Some(found) if !found.is_empty() => return Some(found),
        None if is_code_extension(ext) => {
            if let Some(dedicated) = dedicated_lang_for_ext(ext) {
                return Some(dedicated);
            }
        }
        _ => {}
    }
    (!is_prose_stem(stem) && is_code_extension(ext)).then_some("auto")
}

fn lookup_name(name: &str) -> Option<&'static str> {
    PATHS
        .binary_search_by(|(k, _)| (*k).cmp(name))
        .ok()
        .map(|i| PATHS[i].1)
        .or_else(|| {
            PATHS[1..23]
                .iter()
                .find(|(k, _)| k.len() > 1 && k.eq_ignore_ascii_case(name))
                .map(|(_, v)| *v)
        })
}

fn lookup_lower(key: &str) -> Option<&'static str> {
    let lower = || key.bytes().map(|b| b.to_ascii_lowercase());
    PATHS.binary_search_by(|(k, _)| k.bytes().cmp(lower())).ok().map(|i| PATHS[i].1)
}

fn dedicated_lang_for_ext(ext: &str) -> Option<&'static str> {
    #[cfg(feature = "syntax")]
    {
        let lang = rune_highlights::Lang::from_name(ext)?;
        (lang != rune_highlights::Lang::PLAIN).then(|| lang.name())
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = ext;
        None
    }
}

#[inline]
fn is_prose_stem(stem: &str) -> bool {
    stem.eq_ignore_ascii_case("license") || stem.eq_ignore_ascii_case("copying")
}

fn is_code_extension(ext: &str) -> bool {
    if ext.is_empty() || ext.ends_with('~') || ext.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let lower = || ext.bytes().map(|b| b.to_ascii_lowercase());
    NON_CODE_EXTENSIONS.binary_search_by(|k| k.bytes().cmp(lower())).is_err()
}

/// File names and extensions Desktop's diffs and file views name a language by (Pierre's
/// `getFiletypeFromFileName`, `@pierre/diffs` 1.6.1), sorted; an empty name where Highlights has no lexer, so the file draws plain.
const PATHS: [(&str, &str); 357] = [
    ("1c", ""), ("Appraisals", "ruby"), ("BUCK", "python"), ("BUILD", "python"), ("Berksfile", "ruby"),
    ("Brewfile", "ruby"), ("CMakeLists.txt", "cmake"), ("CODEOWNERS", ""), ("COMMIT_EDITMSG", "git-commit"), ("Capfile", "ruby"),
    ("Dangerfile", "ruby"), ("Dockerfile", "dockerfile"), ("Gemfile", "ruby"), ("Guardfile", "ruby"), ("Makefile", "makefile"),
    ("P", ""), ("PACKAGE", "python"), ("R", "r"), ("Rakefile", "ruby"), ("Thorfile", "ruby"),
    ("Tiltfile", "python"), ("Vagrantfile", "ruby"), ("WORKSPACE", "python"), ("abap", ""), ("ada", ""),
    ("adb", ""), ("ado", ""), ("adoc", ""), ("ads", ""), ("apl", ""),
    ("applescript", ""), ("ara", ""), ("arb", "ruby"), ("as", ""), ("asciidoc", ""),
    ("asm", "asm"), ("astro", "astro"), ("awk", ""), ("bal", ""), ("bas", ""),
    ("bash", "zsh"), ("bat", "cmd"), ("bazel", "python"), ("be", ""), ("beancount", ""),
    ("bib", ""), ("bicep", ""), ("blade.php", ""), ("bsl", ""), ("builder", "ruby"),
    ("bxl", "python"), ("bzl", "python"), ("bzlmod", "python"), ("c", "c"), ("cairo", ""),
    ("cbl", ""), ("cc", "cpp"), ("cdc", ""), ("cfg", ""), ("cjs", "javascript"),
    ("cl", "lisp"), ("clar", ""), ("clj", "clojure"), ("cljc", "clojure"), ("cljs", "clojure"),
    ("cls", "tex"), ("cmake", "cmake"), ("cmd", "cmd"), ("cob", ""), ("cobol", ""),
    ("coffee", ""), ("component.html", "angular-html"), ("component.ts", "angular-ts"), ("conf", ""), ("config", ""),
    ("cpp", "cpp"), ("cql", ""), ("cr", ""), ("cs", "csharp"), ("cshtml", ""),
    ("css", "css"), ("csv", ""), ("cts", "typescript"), ("cue", ""), ("cxx", "cpp"),
    ("cyp", ""), ("cypher", ""), ("d", ""), ("dart", "dart"), ("dax", ""),
    ("desktop", ""), ("device", ""), ("diff", "diff"), ("dm", ""), ("do", ""),
    ("dockerfile", "dockerfile"), ("dta", ""), ("edge", ""), ("el", "emacs-lisp"), ("elm", "elm"),
    ("env", ""), ("erb", ""), ("erl", "erlang"), ("ex", "elixir"), ("exs", "elixir"),
    ("f", "fortran-fixed-form"), ("f03", "f03"), ("f08", "f08"), ("f18", ""), ("f77", "f77"),
    ("f90", "fortran-free-form"), ("f95", "fortran-free-form"), ("feature", ""), ("fish", ""), ("fnl", ""),
    ("for", "fortran-fixed-form"), ("frag", "glsl"), ("fs", "fsharp"), ("fsi", "fsharp"), ("fsx", "fsharp"),
    ("ftl", ""), ("fx", "hlsl"), ("gd", "gdscript"), ("gdshader", "gdshader"), ("gemspec", "ruby"),
    ("git-rebase-todo", "git-rebase"), ("gjs", ""), ("gleam", "gleam"), ("glsl", "glsl"), ("gnuplot", ""),
    ("go", "go"), ("gp", ""), ("gql", "graphql"), ("graphql", "graphql"), ("groovy", "groovy"),
    ("gs", ""), ("gts", ""), ("gvy", "groovy"), ("h", "objective-cpp"), ("hack", ""),
    ("haml", ""), ("handlebars", ""), ("hbs", ""), ("hcl", "hcl"), ("hh", "cpp"),
    ("hjson", ""), ("hlsl", "hlsl"), ("hpp", "cpp"), ("hrl", "erlang"), ("hs", "haskell"),
    ("htaccess", ""), ("htm", "html"), ("html", "html"), ("http", ""), ("hx", ""),
    ("hxml", ""), ("hy", ""), ("imba", ""), ("ini", ""), ("j2", ""),
    ("jade", ""), ("java", "java"), ("jbuilder", "ruby"), ("jinja", ""), ("jinja2", ""),
    ("jison", ""), ("jl", "julia"), ("js", "javascript"), ("json", "json"), ("json5", "json5"),
    ("jsonc", "jsonc"), ("jsonl", "jsonl"), ("jsonnet", ""), ("jssm", ""), ("jsx", "jsx"),
    ("kql", ""), ("kt", "kotlin"), ("kts", "kts"), ("lean", ""), ("less", "less"),
    ("lhs", "haskell"), ("libsonnet", ""), ("liquid", ""), ("lisp", "lisp"), ("lit", ""),
    ("ll", ""), ("log", ""), ("logo", ""), ("lsp", "lisp"), ("ltx", "tex"),
    ("lua", "lua"), ("luau", ""), ("m", ""), ("makefile", "makefile"), ("markdown", "markdown"),
    ("marko", ""), ("mat", "matlab"), ("md", "markdown"), ("mdc", ""), ("mdx", "mdx"),
    ("mediawiki", ""), ("mermaid", ""), ("mips", ""), ("mjs", "javascript"), ("mk", "makefile"),
    ("ml", "ocaml"), ("mli", "ocaml"), ("mll", "ocaml"), ("mly", "ocaml"), ("mm", "objective-cpp"),
    ("mmd", ""), ("mojo", ""), ("move", ""), ("mts", "typescript"), ("nar", ""),
    ("nb", ""), ("nf", ""), ("nim", "nim"), ("nimble", "nim"), ("nims", "nim"),
    ("nix", "nix"), ("nu", ""), ("odin", ""), ("p", "pascal"), ("p6", ""),
    ("pas", "pascal"), ("patch", "diff"), ("pcss", ""), ("php", "php"), ("phtml", "php"),
    ("pl", ""), ("pl6", ""), ("pls", ""), ("plt", ""), ("pm", "perl"),
    ("po", ""), ("podspec", "ruby"), ("polar", ""), ("pot", ""), ("potx", ""),
    ("pp", ""), ("pq", ""), ("pqm", ""), ("prisma", ""), ("pro", ""),
    ("properties", ""), ("proto", "protobuf"), ("ps1", "powershell"), ("psd1", "powershell"), ("psm1", "powershell"),
    ("pug", ""), ("purs", ""), ("py", "python"), ("pyi", "python"), ("pyw", "python"),
    ("ql", ""), ("qml", ""), ("qmldir", ""), ("qss", ""), ("r", "r"),
    ("rabl", "ruby"), ("rake", "ruby"), ("raku", ""), ("razor", ""), ("rb", "ruby"),
    ("rbw", "ruby"), ("reg", ""), ("regex", ""), ("rel", ""), ("res", "gdresource"),
    ("rest", ""), ("rkt", ""), ("rktl", ""), ("rq", ""), ("rs", "rust"),
    ("rst", ""), ("ru", "ruby"), ("s", ""), ("sas", ""), ("sass", "sass"),
    ("sc", "scala"), ("scala", "scala"), ("scm", "scheme"), ("scpt", ""), ("scss", "scss"),
    ("sdbl", ""), ("service", ""), ("sh", "zsh"), ("shader", ""), ("shadergraph", ""),
    ("sky", "python"), ("sld", "scheme"), ("socket", ""), ("sol", "solidity"), ("soy", ""),
    ("sparql", ""), ("spl", ""), ("sql", "sql"), ("ss", "scheme"), ("st", ""),
    ("star", "python"), ("sty", "tex"), ("styl", ""), ("stylus", ""), ("sv", ""),
    ("svelte", "svelte"), ("svh", ""), ("swift", "swift"), ("t", "perl"), ("talon", ""),
    ("tasl", ""), ("tcl", ""), ("templ", ""), ("tex", "tex"), ("tf", "tf"),
    ("tfvars", "tfvars"), ("timer", ""), ("toml", "toml"), ("tres", "gdresource"), ("trigger", ""),
    ("ts", "typescript"), ("tsp", ""), ("tsv", ""), ("tsx", "tsx"), ("ttl", ""),
    ("twig", ""), ("typ", ""), ("v", ""), ("vala", ""), ("vapi", ""),
    ("vb", ""), ("vbs", ""), ("vert", "glsl"), ("vh", ""), ("vhd", ""),
    ("vhdl", ""), ("vim", ""), ("vine.ts", ""), ("vue", "vue"), ("vv", ""),
    ("vy", ""), ("wasm", "wasm"), ("wat", "wasm"), ("wgsl", "wgsl"), ("wiki", ""),
    ("wit", ""), ("wl", ""), ("wy", ""), ("xml", "xml"), ("xsl", ""),
    ("xslt", ""), ("yaml", "yaml"), ("yml", "yml"), ("zig", "zig"), ("zs", ""),
    ("zsh", "zsh"), ("🔥", ""),
];

#[cfg(all(test, feature = "syntax"))]
pub(super) fn non_code_extensions() -> &'static [&'static str] {
    &NON_CODE_EXTENSIONS
}

const NON_CODE_EXTENSIONS: [&str; 187] = [
    "7z", "a", "aac", "adoc", "ai", "apk", "arrow", "asc", "asciidoc", "avi", "avif", "avro",
    "bak", "bib", "bin", "bmp", "bz2", "cer", "cfg", "changelog", "citation", "class", "conf",
    "config", "copying", "crt", "csv", "dat", "db", "deb", "der", "desktop", "device", "dist",
    "dll", "dmg", "doc", "dockerignore", "docx", "ds_store", "dta", "dylib", "editorconfig",
    "eml", "env", "eot", "eps", "epub", "err", "eslintignore", "example", "exe", "feather",
    "feature", "flac", "gif", "gitattributes", "gitignore", "gitkeep", "gitmodules", "gpg", "gz",
    "htaccess", "http", "icns", "ico", "ignore", "ini", "ipa", "iso", "jar", "jpeg", "jpg",
    "key", "lib", "license", "local", "lock", "lockb", "log", "logs", "lz4", "m4a", "m4v",
    "mailmap", "man", "mbox", "mdc", "mediawiki", "mkv", "mov", "mp3", "mp4", "msi", "news",
    "notice", "npmignore", "o", "obj", "ogg", "old", "opus", "orc", "org", "orig", "otf", "out",
    "p12", "parquet", "patents", "path", "pdf", "pem", "pfx", "pkg", "plain", "plist", "png",
    "po", "pod", "pot", "potx", "ppt", "pptx", "prettierignore", "properties", "ps", "psd", "psv",
    "pub", "pyc", "pyd", "pyo", "qmldir", "rar", "readme", "reg", "rej", "rest", "rlib", "rmeta",
    "rpm", "rst", "rtf", "sample", "service", "sha256", "sha512", "sig", "snap", "so", "socket",
    "sqlite", "sqlite3", "srt", "ssv", "sum", "swo", "swp", "tar", "target", "temp", "texi",
    "text", "tgz", "tif", "tiff", "timer", "tmp", "todo", "tsv", "ttf", "txt", "vtt", "war",
    "wav", "webm", "webp", "whl", "wiki", "woff", "woff2", "xls", "xlsx", "xz", "zip", "zst",
];

