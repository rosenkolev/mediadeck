//! The Dependency Rule: inner layers never name outer layers, devices or data formats.

use std::path::Path;

/// Modules outside the layers, not yet split into them.
const UNSPLIT: [&str; 11] =
    ["audio", "bluetooth", "cec", "checks", "display", "dlna", "mqtt", "net", "privilege", "web", "main"];
/// Crates that do I/O or define a data format.
const IO_CRATES: [&str; 11] =
    ["alsa", "axum", "evdev", "libc", "rumqttc", "serde_json", "socket2", "symphonia", "tokio", "ureq", "zbus"];

struct Layer {
    dir: &'static str,
    /// Modules of this crate the layer must not use.
    banned_modules: Vec<&'static str>,
    /// External crates the layer must not use.
    banned_crates: Vec<&'static str>,
}

fn layers() -> Vec<Layer> {
    let outer = |extra: &[&'static str]| -> Vec<&'static str> { UNSPLIT.iter().chain(extra).copied().collect() };
    vec![
        Layer {
            dir: "src/domain",
            banned_modules: outer(&["application", "infrastructure"]),
            banned_crates: IO_CRATES.iter().chain(&["log"]).copied().collect(),
        },
        Layer {
            dir: "src/application",
            banned_modules: outer(&["infrastructure"]),
            banned_crates: IO_CRATES.iter().filter(|c| **c != "tokio").copied().collect(),
        },
        Layer { dir: "src/infrastructure", banned_modules: outer(&[]), banned_crates: Vec::new() },
    ]
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The code without its test module: tests may use anything.
fn production_code(text: &str) -> &str {
    text.split("#[cfg(test)]\nmod tests").next().unwrap_or(text)
}

fn uses(code: &str, name: &str) -> bool {
    let word =
        |s: &str| code.match_indices(s).any(|(i, _)| !code[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_'));
    word(&format!("{name}::")) || word(&format!("use {name}"))
}

#[test]
fn inner_layers_never_name_outer_ones() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut broken = Vec::new();
    for layer in layers() {
        let mut files = Vec::new();
        rust_files(&root.join(layer.dir), &mut files);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let code = production_code(&text);
            let modules = layer.banned_modules.iter().filter(|m| uses(code, &format!("crate::{m}")));
            let crates = layer.banned_crates.iter().filter(|c| uses(code, c));
            for name in modules.chain(crates) {
                broken.push(format!("{} uses {name}", file.strip_prefix(root).unwrap().display()));
            }
        }
    }
    assert!(broken.is_empty(), "Dependency Rule broken:\n{}", broken.join("\n"));
}
