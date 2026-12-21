//! The language Desktop's diffs and file views colour a file as, from its name.

/// The Highlights language name for the file at `path` (`/` or `\` separated): the whole file
/// name (`Makefile`, `CMakeLists.txt`), else a two-part extension (`component.ts`), else the
/// extension, matched case-insensitively against Desktop's path table and Highlights' dedicated
/// language aliases (`.svg`, `.xsd`, `.cu`, `.c3`, `.zon`, `.gradle`, `.sbt`, `.edn`, ...),
/// falling back to `"auto"` (`Lang::AUTO`) for unrecognized code-like file extensions (`.blood`,
/// `.capnp`, `.purs`, `.jison`, `.soy`, ...).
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
static PATHS: [(&str, &str); 357] = [
    ("1c", "bsl"), ("Appraisals", "ruby"), ("BUCK", "python"), ("BUILD", "python"), ("Berksfile", "ruby"),
    ("Brewfile", "ruby"), ("CMakeLists.txt", "cmake"), ("CODEOWNERS", ""), ("COMMIT_EDITMSG", "git-commit"), ("Capfile", "ruby"),
    ("Dangerfile", "ruby"), ("Dockerfile", "dockerfile"), ("Gemfile", "ruby"), ("Guardfile", "ruby"), ("Makefile", "makefile"),
    ("P", ""), ("PACKAGE", "python"), ("R", "r"), ("Rakefile", "ruby"), ("Thorfile", "ruby"),
    ("Tiltfile", "python"), ("Vagrantfile", "ruby"), ("WORKSPACE", "python"), ("abap", "abap"), ("ada", "ada"),
    ("adb", "ada"), ("ado", ""), ("adoc", ""), ("ads", "ada"), ("apl", "apl"),
    ("applescript", "applescript"), ("ara", "hack"), ("arb", "ruby"), ("as", ""), ("asciidoc", ""),
    ("asm", "asm"), ("astro", "astro"), ("awk", "awk"), ("bal", "ballerina"), ("bas", ""),
    ("bash", "zsh"), ("bat", "cmd"), ("bazel", "python"), ("be", "berry"), ("beancount", "beancount"),
    ("bib", ""), ("bicep", "bicep"), ("blade.php", "blade"), ("bsl", "bsl"), ("builder", "ruby"),
    ("bxl", "python"), ("bzl", "python"), ("bzlmod", "python"), ("c", "c"), ("cairo", "cairo"),
    ("cbl", "cobol"), ("cc", "cpp"), ("cdc", "cadence"), ("cfg", ""), ("cjs", "javascript"),
    ("cl", "lisp"), ("clar", "common-lisp"), ("clj", "clojure"), ("cljc", "clojure"), ("cljs", "clojure"),
    ("cls", "tex"), ("cmake", "cmake"), ("cmd", "cmd"), ("cob", "cobol"), ("cobol", "cobol"),
    ("coffee", "coffee"), ("component.html", "angular-html"), ("component.ts", "angular-ts"), ("conf", ""), ("config", ""),
    ("cpp", "cpp"), ("cql", "cypher"), ("cr", "ruby"), ("cs", "csharp"), ("cshtml", "razor"),
    ("css", "css"), ("csv", ""), ("cts", "typescript"), ("cue", "cue"), ("cxx", "cpp"),
    ("cyp", ""), ("cypher", "cypher"), ("d", "d"), ("dart", "dart"), ("dax", "dax"),
    ("desktop", ""), ("device", ""), ("diff", "diff"), ("dm", "dream-maker"), ("do", ""),
    ("dockerfile", "dockerfile"), ("dta", ""), ("edge", "blade"), ("el", "emacs-lisp"), ("elm", "elm"),
    ("env", ""), ("erb", "erb"), ("erl", "erlang"), ("ex", "elixir"), ("exs", "elixir"),
    ("f", "fortran-fixed-form"), ("f03", "f03"), ("f08", "f08"), ("f18", "fortran-free-form"), ("f77", "f77"),
    ("f90", "fortran-free-form"), ("f95", "fortran-free-form"), ("feature", ""), ("fish", "fish"), ("fnl", "clojure"),
    ("for", "fortran-fixed-form"), ("frag", "glsl"), ("fs", "fsharp"), ("fsi", "fsharp"), ("fsx", "fsharp"),
    ("ftl", "fluent"), ("fx", "hlsl"), ("gd", "gdscript"), ("gdshader", "gdshader"), ("gemspec", "ruby"),
    ("git-rebase-todo", "git-rebase"), ("gjs", "glimmer-js"), ("gleam", "gleam"), ("glsl", "glsl"), ("gnuplot", "gnuplot"),
    ("go", "go"), ("gp", "gnuplot"), ("gql", "graphql"), ("graphql", "graphql"), ("groovy", "groovy"),
    ("gs", ""), ("gts", "glimmer-ts"), ("gvy", "groovy"), ("h", "objective-cpp"), ("hack", "hack"),
    ("haml", "haml"), ("handlebars", "handlebars"), ("hbs", "handlebars"), ("hcl", "hcl"), ("hh", "cpp"),
    ("hjson", "hjson"), ("hlsl", "hlsl"), ("hpp", "cpp"), ("hrl", "erlang"), ("hs", "haskell"),
    ("htaccess", ""), ("htm", "html"), ("html", "html"), ("http", ""), ("hx", "haxe"),
    ("hxml", "shellscript"), ("hy", "clojure"), ("imba", "imba"), ("ini", ""), ("j2", "jinja"),
    ("jade", "pug"), ("java", "java"), ("jbuilder", "ruby"), ("jinja", "jinja"), ("jinja2", "jinja"),
    ("jison", ""), ("jl", "julia"), ("js", "javascript"), ("json", "json"), ("json5", "json5"),
    ("jsonc", "jsonc"), ("jsonl", "jsonl"), ("jsonnet", "jsonnet"), ("jssm", ""), ("jsx", "jsx"),
    ("kql", "kusto"), ("kt", "kotlin"), ("kts", "kts"), ("lean", "lean"), ("less", "less"),
    ("lhs", "haskell"), ("libsonnet", "jsonnet"), ("liquid", "liquid"), ("lisp", "lisp"), ("lit", "typescript"),
    ("ll", "llvm"), ("log", ""), ("logo", ""), ("lsp", "lisp"), ("ltx", "tex"),
    ("lua", "lua"), ("luau", "luau"), ("m", ""), ("makefile", "makefile"), ("markdown", "markdown"),
    ("marko", "marko"), ("mat", "matlab"), ("md", "markdown"), ("mdc", ""), ("mdx", "mdx"),
    ("mediawiki", ""), ("mermaid", "mermaid"), ("mips", "asm"), ("mjs", "javascript"), ("mk", "makefile"),
    ("ml", "ocaml"), ("mli", "ocaml"), ("mll", "ocaml"), ("mly", "ocaml"), ("mm", "objective-cpp"),
    ("mmd", "mermaid"), ("mojo", "python"), ("move", "move"), ("mts", "typescript"), ("nar", ""),
    ("nb", ""), ("nf", "groovy"), ("nim", "nim"), ("nimble", "nim"), ("nims", "nim"),
    ("nix", "nix"), ("nu", "nushell"), ("odin", "odin"), ("p", "pascal"), ("p6", "raku"),
    ("pas", "pascal"), ("patch", "diff"), ("pcss", "css"), ("php", "php"), ("phtml", "php"),
    ("pl", ""), ("pl6", "raku"), ("pls", ""), ("plt", ""), ("pm", "perl"),
    ("po", ""), ("podspec", "ruby"), ("polar", ""), ("pot", ""), ("potx", ""),
    ("pp", ""), ("pq", "powerquery"), ("pqm", ""), ("prisma", "prisma"), ("pro", ""),
    ("properties", ""), ("proto", "protobuf"), ("ps1", "powershell"), ("psd1", "powershell"), ("psm1", "powershell"),
    ("pug", "pug"), ("purs", ""), ("py", "python"), ("pyi", "python"), ("pyw", "python"),
    ("ql", "codeql"), ("qml", "qml"), ("qmldir", ""), ("qss", "css"), ("r", "r"),
    ("rabl", "ruby"), ("rake", "ruby"), ("raku", "raku"), ("razor", "razor"), ("rb", "ruby"),
    ("rbw", "ruby"), ("reg", ""), ("regex", "regexp"), ("rel", ""), ("res", "gdresource"),
    ("rest", ""), ("rkt", "common-lisp"), ("rktl", "common-lisp"), ("rq", "sparql"), ("rs", "rust"),
    ("rst", ""), ("ru", "ruby"), ("s", ""), ("sas", "sas"), ("sass", "sass"),
    ("sc", "scala"), ("scala", "scala"), ("scm", "scheme"), ("scpt", "applescript"), ("scss", "scss"),
    ("sdbl", "sdbl"), ("service", ""), ("sh", "zsh"), ("shader", "shaderlab"), ("shadergraph", ""),
    ("sky", "python"), ("sld", "scheme"), ("socket", ""), ("sol", "solidity"), ("soy", ""),
    ("sparql", "sparql"), ("spl", "splunk"), ("sql", "sql"), ("ss", "scheme"), ("st", "smalltalk"),
    ("star", "python"), ("sty", "tex"), ("styl", "stylus"), ("stylus", "stylus"), ("sv", "verilog"),
    ("svelte", "svelte"), ("svh", "verilog"), ("swift", "swift"), ("t", "perl"), ("talon", "talonscript"),
    ("tasl", ""), ("tcl", "tcl"), ("templ", "templ"), ("tex", "tex"), ("tf", "tf"),
    ("tfvars", "tfvars"), ("timer", ""), ("toml", "toml"), ("tres", "gdresource"), ("trigger", ""),
    ("ts", "typescript"), ("tsp", "typescript"), ("tsv", ""), ("tsx", "tsx"), ("ttl", "turtle"),
    ("twig", "twig"), ("typ", "typst"), ("v", "v"), ("vala", "csharp"), ("vapi", ""),
    ("vb", "vb"), ("vbs", "vb"), ("vert", "glsl"), ("vh", ""), ("vhd", "vhdl"),
    ("vhdl", "vhdl"), ("vim", "viml"), ("vine.ts", "typescript"), ("vue", "vue"), ("vv", ""),
    ("vy", "python"), ("wasm", "wasm"), ("wat", "wasm"), ("wgsl", "wgsl"), ("wiki", ""),
    ("wit", "wit"), ("wl", "wolfram"), ("wy", ""), ("xml", "xml"), ("xsl", "xml"),
    ("xslt", "xml"), ("yaml", "yaml"), ("yml", "yml"), ("zig", "zig"), ("zs", "zenscript"),
    ("zsh", "zsh"), ("🔥", "python"),
];

#[cfg(all(test, feature = "syntax"))]
pub(super) fn non_code_extensions() -> &'static [&'static str] {
    &NON_CODE_EXTENSIONS
}

static NON_CODE_EXTENSIONS: [&str; 187] = [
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

