//! Every setup problem's "More help" link leads to a section of the troubleshooting guide.

use std::path::Path;

/// GitHub's anchor for a Markdown heading.
fn anchor(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_help_link_has_a_troubleshooting_section() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let guide = std::fs::read_to_string(root.join("docs/troubleshooting.md")).unwrap();
    let anchors: Vec<String> = guide
        .lines()
        .filter_map(|l| l.trim_start_matches('#').strip_prefix(' ').filter(|_| l.starts_with('#')))
        .map(anchor)
        .collect();
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut missing = Vec::new();
    let mut found = 0;
    for file in files {
        let code = std::fs::read_to_string(&file).unwrap();
        for part in code.split(".help(\"").skip(1) {
            let id = &part[..part.find('"').unwrap()];
            found += 1;
            if !anchors.iter().any(|a| a == id) {
                missing.push(format!("{}: {id}", file.display()));
            }
        }
    }
    assert!(found > 10, "no help links found");
    assert!(missing.is_empty(), "help links without a section in docs/troubleshooting.md: {missing:#?}");
}

#[test]
fn anchors_follow_github() {
    assert_eq!(anchor("\"BlueZ not reachable\" or \"No adapter\""), "bluez-not-reachable-or-no-adapter");
    assert_eq!(anchor("The phone's power key turns the board off"), "the-phones-power-key-turns-the-board-off");
    assert_eq!(
        anchor("No HDMI-CEC adapter found, or a port is missing"),
        "no-hdmi-cec-adapter-found-or-a-port-is-missing"
    );
}
