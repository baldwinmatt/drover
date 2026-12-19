#[test]
fn a_tab_label_is_the_friendly_name_then_the_run_id_and_stays_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    // Generated when the owner gave none, as the UI shows it.
    assert_eq!(
        super::launch_tab_label(&run),
        format!("{} [{}]", run.display_name(), run.id)
    );
    assert!(super::launch_tab_label(&run).starts_with("Agent 1 ["));
    let named = |name: &str| {
        let mut r = run.clone();
        r.custom_name = Some(name.into());
        r
    };
    // Control characters go, whitespace collapses, the ID is never cut.
    let messy = named("Fix\u{1b}[31m  the\n\tbug");
    assert_eq!(
        super::launch_tab_label(&messy),
        format!("Fix the bug [{}]", run.id)
    );
    // A whole CSI sequence goes (parameters, intermediates, final byte), in
    // both the 7-bit and the C1 form; a lone ESC (before a control character)
    // drops alone.
    assert_eq!(
        super::launch_tab_label(&named(
            "a\u{1b}[1;38;5;196mb\u{1b}[2 qc\u{9b}0md\u{1b}\u{7}e"
        )),
        format!("abcde [{}]", run.id)
    );
    // Bidi controls, zero-width characters and the BOM go; the ID stays last.
    let spoofed = named("evil\u{202e}gnp.exe\u{2066}x\u{2069}\u{200b}\u{200f}\u{feff} run");
    assert_eq!(
        super::launch_tab_label(&spoofed),
        format!("evilgnp.exex run [{}]", run.id)
    );
    assert!(super::launch_tab_label(&spoofed).ends_with(&format!(" [{}]", run.id)));
    let long = named(&"\u{e9}".repeat(200));
    let label = super::launch_tab_label(&long);
    assert_eq!(label.chars().count(), 48 + 2 + run.id.chars().count() + 1);
    assert!(
        label.ends_with(&format!("\u{2026} [{}]", run.id)),
        "{label}"
    );
    // A name of only control characters falls back to the CLI's name.
    assert_eq!(
        super::launch_tab_label(&named("\u{7}\u{7}")),
        format!("Codex [{}]", run.id)
    );
    // Without a recorded label an older run is found by its old label; the
    // recorded one wins after a rename.
    assert_eq!(
        super::recorded_launch_tab_label(&run),
        format!("codex {}", run.id)
    );
    let mut recorded = run.clone();
    recorded.tab_label = Some(super::launch_tab_label(&run));
    recorded.custom_name = Some("Renamed".into());
    assert_eq!(
        super::recorded_launch_tab_label(&recorded),
        format!("Agent 1 [{}]", run.id)
    );
}
#[test]
fn tab_names_lose_every_escape_and_format_character_but_keep_the_text_after_a_broken_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    let name = |text: &str| {
        let mut r = run.clone();
        r.custom_name = Some(text.into());
        super::tab_name(&r)
    };
    let label = |text: &str| {
        let mut r = run.clone();
        r.custom_name = Some(text.into());
        super::launch_tab_label(&r)
    };
    // OSC ends at BEL or ST, whatever its payload; DCS, PM, APC and SOS too.
    assert_eq!(name("x\u{1b}]0;evil title\u{7}y"), "xy");
    assert_eq!(name("x\u{1b}]8;;http://e.example/\u{1b}\\y"), "xy");
    assert_eq!(
        name("x\u{1b}Pq#0;2;0;0;0\u{1b}\\y\u{1b}^pm\u{7}\u{1b}_apc\u{7}z"),
        "xyz"
    );
    assert_eq!(name("x\u{9d}0;title\u{9c}y"), "xy");
    // Two-byte escapes with an intermediate.
    assert_eq!(name("a\u{1b}(Bb\u{1b})0c\u{1b}#8d"), "abcd");
    // An escape that is cut off costs only itself.
    assert_eq!(name("name\u{1b}"), "name");
    assert_eq!(name("name\u{1b}["), "name");
    assert_eq!(name("name\u{1b}[12"), "name");
    assert_eq!(name("ab\u{1b}[12\u{7}cd"), "abcd");
    assert_eq!(name("ab\u{1b}[12\nrest of it"), "ab rest of it");
    assert_eq!(name("ab\u{1b}]no terminator here"), "abno terminator here");
    assert_eq!(name("ab\u{1b}Pno terminator here"), "abno terminator here");
    let far = format!("ab\u{1b}]{}\u{7}cd", "p".repeat(40));
    assert!(name(&far).ends_with("cd"), "{}", name(&far));
    assert!(name(&far).starts_with("ab"), "{}", name(&far));
    // A CSI sequence is consumed whole however long its parameters run.
    let long = format!("a\u{1b}[{}mb", "1".repeat(100));
    assert_eq!(name(&long), "ab");
    assert!(label(&long).starts_with("ab ["));
    let intermediates = format!("a\u{1b}{}Bb", " ".repeat(40));
    assert_eq!(name(&intermediates), "ab");
    // Format characters (category Cf) go, each of the added ranges once.
    assert_eq!(
        name("a\u{ad}b\u{61c}c\u{180e}d\u{200b}e\u{2060}f\u{2064}g\u{206a}h\u{206f}i\u{fff9}j\u{fffb}k\u{e0001}l\u{e007f}m\u{202a}n\u{2066}o"),
        "abcdefghijklmno"
    );
    // Text that is left empty falls back to the CLI's name.
    assert_eq!(
        label("\u{1b}]0;t\u{7}\u{200b}\u{2060}"),
        format!("Codex [{}]", run.id)
    );
    // The cut counts only what is left: 48 characters stay whole, 49 are cut.
    let exact = format!("\u{1b}[31m{}{}", "\u{e9}".repeat(48), "\u{200b}".repeat(10));
    assert_eq!(name(&exact), "\u{e9}".repeat(48));
    let over = format!("\u{1b}[31m{}{}", "\u{e9}".repeat(49), "\u{200b}".repeat(10));
    assert_eq!(name(&over), format!("{}\u{2026}", "\u{e9}".repeat(47)));
    assert!(label(&over).ends_with(&format!(" [{}]", run.id)));
}

fn name_of(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let mut run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    run.custom_name = Some(text.into());
    super::tab_name(&run)
}

#[test]
fn a_bare_two_byte_escape_is_dropped_completely() {
    for escape in ["c", "7", "8", "=", ">", "M", "D", "E", "H", "\\"] {
        assert_eq!(
            name_of(&format!("a\u{1b}{escape}b")),
            "ab",
            "ESC {escape} keeps its final character"
        );
    }
    // A lone ESC and one before a control character still drop alone.
    assert_eq!(name_of("name\u{1b}"), "name");
    assert_eq!(name_of("a\u{1b}\nb"), "a b");
}

#[test]
fn a_format_character_outside_the_common_set_is_dropped() {
    let all = [
        '\u{0600}',
        '\u{0605}',
        '\u{06dd}',
        '\u{070f}',
        '\u{0890}',
        '\u{0891}',
        '\u{08e2}',
        '\u{110bd}',
        '\u{110cd}',
        '\u{13430}',
        '\u{1343f}',
        '\u{1bca0}',
        '\u{1bca3}',
        '\u{1d173}',
        '\u{1d17a}',
    ];
    for c in all {
        assert_eq!(
            name_of(&format!("a{c}b")),
            "ab",
            "U+{:04X} survives",
            c as u32
        );
    }
}
