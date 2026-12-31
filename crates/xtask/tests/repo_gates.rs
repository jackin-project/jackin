// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

use jackin_xtask::{
    Check, CiStep, CommentsCheck, ContainersCheck, ErrorsCheck, LayersCheck, PinsCheck, Repo,
    ScreenCheck, Violation,
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

type Found = (CiStep, String, Option<u32>);

const PIN: &str = env!("CARGO_PKG_RUST_VERSION");
const OTHER: &str = "1.0.0";

#[derive(Clone, Copy)]
enum Dep {
    Normal(&'static str),
    Dev(&'static str),
    Renamed(&'static str, &'static str),
}

impl Dep {
    fn name(self) -> &'static str {
        match self {
            Dep::Normal(name) | Dep::Dev(name) => name,
            Dep::Renamed(_, package) => package,
        }
    }
}

type Specs = Vec<(&'static str, Vec<Dep>)>;

struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new(specs: &Specs) -> Result<Self, Box<dyn Error>> {
        let fixture = Self {
            dir: tempfile::tempdir()?,
        };
        fixture.write(".gitignore", "target/\n")?;
        let members: Vec<String> = specs
            .iter()
            .map(|(name, _)| format!("\"crates/{name}\""))
            .collect();
        let mut shared: Vec<&str> = specs
            .iter()
            .flat_map(|(_, deps)| deps.iter())
            .filter(|dep| !matches!(dep, Dep::Renamed(..)))
            .map(|dep| dep.name())
            .collect();
        shared.sort_unstable();
        shared.dedup();
        let shared: String = shared
            .iter()
            .map(|name| [*name, " = \"0.1.0\"\n"].concat())
            .collect();
        fixture.write(
            "Cargo.toml",
            &format!(
                "[workspace]\nmembers = [{}]\nresolver = \"3\"\n\n[workspace.package]\nrust-version = \"{PIN}\"\n\n[workspace.dependencies]\n{shared}",
                members.join(", ")
            ),
        )?;
        for (name, deps) in specs {
            fixture.write(&format!("crates/{name}/Cargo.toml"), &manifest(name, deps))?;
            fixture.write(&format!("crates/{name}/src/lib.rs"), "")?;
        }
        Ok(fixture)
    }

    fn write(&self, relative: &str, text: &str) -> TestResult {
        let path = self.dir.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> TestResult {
        let status = jackin_testkit::git_command()
            .args(args)
            .current_dir(self.dir.path())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("git {args:?} exited with {status}").into())
        }
    }

    fn write_bytes(&self, relative: &str, bytes: &[u8]) -> TestResult {
        let path = self.dir.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
        Ok(())
    }

    fn remove(&self, relative: &str) -> TestResult {
        fs::remove_file(self.dir.path().join(relative))?;
        Ok(())
    }

    fn write_pins(
        &self,
        cargo: &str,
        toolchain: &str,
        mise_tool: &str,
        fast: &str,
        no_docs: &str,
    ) -> TestResult {
        let root = fs::read_to_string(self.dir.path().join("Cargo.toml"))?;
        self.write(
            "Cargo.toml",
            &root.replace(
                &format!("rust-version = \"{PIN}\""),
                &format!("rust-version = \"{cargo}\""),
            ),
        )?;
        self.write(
            "rust-toolchain.toml",
            &format!("[toolchain]\nchannel = \"{toolchain}\"\n"),
        )?;
        self.write("mise.toml", &mise_text(mise_tool, fast, no_docs))
    }

    fn prepare(&self) -> TestResult {
        self.git(&["init", "-q"])?;
        self.git(&["add", "-A"])
    }

    fn open_at(&self, relative: &str) -> Result<Repo, Box<dyn Error>> {
        Ok(Repo::open(self.dir.path().join(relative))?)
    }

    fn repo(&self) -> Result<Repo, Box<dyn Error>> {
        self.prepare()?;
        self.open_at(".")
    }
}

fn mise_text(tool: &str, fast: &str, no_docs: &str) -> String {
    format!(
        "[tools]\nrust = {{ version = \"{tool}\", profile = \"minimal\" }}\n\n[tasks.\"ci:fast\"]\nrun = \"mbx +{fast} xtask ci --fast\"\n\n[tasks.\"ci:full\"]\nrun = \"mbx +{no_docs} xtask ci --no-docs\"\n"
    )
}

fn text(lines: &[&str]) -> String {
    let mut joined = lines.join("\n");
    joined.push('\n');
    joined
}

fn at(step: CiStep, path: &str, line: u32) -> Found {
    (step, path.to_owned(), Some(line))
}

fn manifest(name: &str, deps: &[Dep]) -> String {
    let mut normal = String::new();
    let mut dev = String::new();
    for dep in deps {
        match dep {
            Dep::Normal(dep) => normal.push_str(&format!("{dep} = {{ workspace = true }}\n")),
            Dep::Dev(dep) => dev.push_str(&format!("{dep} = {{ workspace = true }}\n")),
            Dep::Renamed(alias, package) => normal.push_str(&format!(
                "{alias} = {{ package = \"{package}\", version = \"0.1.0\" }}\n"
            )),
        }
    }
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{normal}\n[dev-dependencies]\n{dev}"
    )
}

fn line_of(text: &str, tag: &str) -> u32 {
    let hits: Vec<usize> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(tag))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(hits.len(), 1, "tag {tag:?} must mark exactly one line");
    u32::try_from(hits[0] + 1).unwrap_or(u32::MAX)
}

fn summary(violations: &[Violation]) -> Vec<Found> {
    violations
        .iter()
        .map(|violation| {
            (
                violation.step,
                violation
                    .path
                    .as_deref()
                    .map(Path::to_string_lossy)
                    .map_or_default(String::from),
                violation.line,
            )
        })
        .collect()
}

fn lines(step: CiStep, path: &str, text: &str, tags: &[&str]) -> Vec<Found> {
    tags.iter()
        .map(|tag| (step, path.to_owned(), Some(line_of(text, tag))))
        .collect()
}

fn manifest_found(step: CiStep, member: &str) -> Found {
    (step, format!("crates/{member}/Cargo.toml"), None)
}

fn bare(names: &[&'static str]) -> Specs {
    names.iter().map(|name| (*name, Vec::new())).collect()
}

fn add(specs: &mut Specs, member: &str, dep: Dep) {
    for (name, deps) in specs.iter_mut() {
        if *name == member {
            deps.push(dep);
        }
    }
}

fn usage_provider() -> Vec<Dep> {
    vec![
        Dep::Normal("jackin-usage-provider-core"),
        Dep::Normal("serde_json"),
    ]
}

fn d14() -> Specs {
    use Dep::{Dev, Normal};
    let core = Normal("jackin-core");
    let image = Normal("jackin-image");
    let openshell = Normal("jackin-openshell");
    let session = Normal("jackin-session");
    let tui = Normal("jackin-tui");
    let testkit = Dev("jackin-testkit");
    vec![
        ("jackin-core", vec![Normal("serde"), Normal("thiserror")]),
        ("jackin-image", vec![core, Normal("tokio"), testkit]),
        (
            "jackin-openshell",
            vec![
                core,
                Normal("tonic"),
                Normal("russh"),
                Normal("openshell-sdk"),
                Normal("openshell-policy"),
                testkit,
            ],
        ),
        ("jackin-session", vec![core, image, openshell, testkit]),
        (
            "jackin-tui",
            vec![core, image, openshell, session, Normal("termrock"), testkit],
        ),
        (
            "jackin-testkit",
            vec![core, image, openshell, session, tui, Normal("jackin-usage")],
        ),
        (
            "jackin",
            vec![
                core,
                image,
                openshell,
                session,
                tui,
                Normal("jackin-usage"),
                Normal("clap"),
                testkit,
            ],
        ),
        (
            "jackin-usage",
            vec![
                core,
                Normal("jackin-usage-provider-core"),
                Normal("jackin-usage-provider-codex"),
                Normal("serde"),
                testkit,
            ],
        ),
        (
            "jackin-usage-provider-core",
            vec![Normal("reqwest"), Normal("serde_json"), Normal("thiserror")],
        ),
        ("jackin-usage-provider-claude", usage_provider()),
        ("jackin-usage-provider-boundless", usage_provider()),
        ("jackin-usage-provider-codex", usage_provider()),
        ("jackin-usage-provider-grok", usage_provider()),
        ("jackin-usage-provider-kimi", usage_provider()),
        ("jackin-usage-provider-minimax", usage_provider()),
        ("jackin-usage-provider-opencode", usage_provider()),
        ("jackin-usage-provider-openrouter", usage_provider()),
        ("jackin-usage-provider-zai", usage_provider()),
        (
            "jackin-xtask",
            vec![
                Normal("jackin-core"),
                Normal("jackin-openshell"),
                Normal("clap"),
                testkit,
            ],
        ),
    ]
}

fn assert_messages(violations: &[Violation], needles: &[&[&str]]) {
    assert_eq!(violations.len(), needles.len());
    for (violation, needles) in violations.iter().zip(needles) {
        for needle in *needles {
            assert!(
                violation.message.contains(needle),
                "message {:?} must name {needle:?}",
                violation.message
            );
        }
    }
}

mod comments {
    use super::*;

    const HEADER: &str =
        "// SPDX-FileCopyrightText: 2026 Alexey Zhokhov\n// SPDX-License-Identifier: Apache-2.0\n";

    const HASH_HEADER: &str =
        "# SPDX-FileCopyrightText: 2026 Alexey Zhokhov\n# SPDX-License-Identifier: Apache-2.0\n";

    fn run(fixture: &Fixture) -> Result<Vec<Found>, Box<dyn Error>> {
        Ok(summary(&CommentsCheck.run(&fixture.repo()?)))
    }

    #[test]
    fn rust_header_and_string_contents_are_not_comments() -> TestResult {
        let source = format!(
            "{HEADER}\nfn f<'a>(x: &'a str) {{\n    let a = \"// x\";\n    let b = \"/* x */\";\n    let c = \"/// x\";\n    let d = r#\"// raw \"q /* \"#;\n    let e = b\"//\";\n    let f = \"\\\" // still string\";\n    let g = '\"';\n    let h = \"a // b\";\n    let i = '/';\n}}\n"
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("crates/jackin-core/src/lib.rs", &source)?;
        assert_eq!(run(&fixture)?, []);
        Ok(())
    }

    #[test]
    fn a_comment_in_the_usage_subtree_is_reported() -> TestResult {
        let source = format!("{HEADER}\n// note\nfn f() {{}}\n");
        let fixture = Fixture::new(&bare(&["jackin-usage"]))?;
        fixture.write("crates/usage/jackin-usage/src/lib.rs", &source)?;
        let expected = lines(
            CiStep::Comments,
            "crates/usage/jackin-usage/src/lib.rs",
            &source,
            &["note"],
        );
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn every_rust_comment_form_is_reported_at_its_line() -> TestResult {
        let late = ["// SPDX-License", "-Identifier: MIT"].concat();
        let source = format!(
            "{HEADER}\n//! inner\nfn f<'a>() {{ // after lifetime\n    let c = '\"'; // after char quote\n    /* one-line */\n    /* start\n       middle\n       end */\n    /* outer /* nested */ tail\n       // inside outer */\n    /** doc block */\n    /// doc line\n    // plain\n}}\n{late}\n"
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("crates/jackin-core/src/lib.rs", &source)?;
        let expected = lines(
            CiStep::Comments,
            "crates/jackin-core/src/lib.rs",
            &source,
            &[
                "inner",
                "after lifetime",
                "after char quote",
                "one-line",
                "/* start",
                "nested",
                "doc block",
                "doc line",
                "plain",
                "Identifier: MIT",
            ],
        );
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    const SWIFT_PATH: &str = "apps/jackin-usage-macos/Sources/JackinUsage/Probe.swift";

    #[test]
    fn swift_header_strings_and_interpolation_are_not_comments() -> TestResult {
        let body = r###"
import Foundation
let a = "// x"
let b = "/* x */"
let c = "a \(f("// nested /* x */")) // still string"
let d = "\(1 + (2)) // tail"
let e = #"// raw "q" \(x) /* "#
let f = ##"a "# // b"##
let g = #"\#(h("// y")) // z"#
let h = """
// inside
/* inside */ \("//")
"""
let i = #"""
// raw inside "quoted"
"""#
let j = "\"// escaped quote"
let k = "" + ""
#if canImport(AppKit)
let l = 1
#endif
"###;
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &format!("{HEADER}{body}"))?;
        assert_eq!(run(&fixture)?, []);
        Ok(())
    }

    #[test]
    fn every_swift_comment_form_is_reported_at_its_line() -> TestResult {
        let late = ["// SPDX-License", "-Identifier: MIT"].concat();
        let trailing = ["let t = 1 // SPDX-License", "-Identifier: Apache-2.0"].concat();
        let body = r##"
// plain
/// doc line
/** doc block */
/* one-line */
/* start
   middle
   end */
/* outer /* nested */ tail
   // inside outer */
let a = 1 // trailing
let b = "\(a /* in interpolation */)"
let c = """
text
"""
// after multiline
let d = #"""
text
"""#
// after raw multiline
let e = "unterminated
// after unterminated
"##;
        let source = format!("{HEADER}{body}{trailing}\n{late}\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected = lines(
            CiStep::Comments,
            SWIFT_PATH,
            &source,
            &[
                "plain",
                "doc line",
                "doc block",
                "one-line",
                "/* start",
                "nested",
                "trailing",
                "in interpolation",
                "after multiline",
                "after raw multiline",
                "let e = ",
                "after unterminated",
                "let t = 1",
                "Identifier: MIT",
            ],
        );
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn swift_extended_regex_literals_do_not_hide_a_trailing_comment() -> TestResult {
        let body = r#"
let a = #/"([^"]*)"/#  // hash-one
let b = ##/"a"/#"/##  // hash-two
let c = #/
  "multi" # not a comment
/#  // hash-multiline
let d = #/a\/#/#  // hash-escaped-slash
let e = ##/a/#b/##  // hash-inner-closer
let f = #/"([^"]*)"/#  // note
"#;
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected = lines(
            CiStep::Comments,
            SWIFT_PATH,
            &source,
            &[
                "hash-one",
                "hash-two",
                "hash-multiline",
                "hash-escaped-slash",
                "hash-inner-closer",
                "note",
            ],
        );
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn swift_backtick_identifiers_are_opaque_and_never_hide_a_comment() -> TestResult {
        let body = r#"
let `class` = 1 // c1 "x"
let `in` = 2 // c2 "x"
let `if` = `class` + `in` // c3 /# tail
let `self` = `class` // c4
"#;
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected = lines(
            CiStep::Comments,
            SWIFT_PATH,
            &source,
            &["c1", "c2", "c3", "c4"],
        );
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    const BARE_SLASH: &str =
        "Swift: put spaces around / (division) or write a regex literal as #/…/#";

    fn bare_slash_lines(fixture: &Fixture) -> Result<Vec<u32>, Box<dyn Error>> {
        Ok(check_messages(fixture)?
            .into_iter()
            .filter(|(_, message)| message == BARE_SLASH)
            .filter_map(|(line, _)| line)
            .collect())
    }

    #[test]
    fn swift_line_start_regex_after_any_statement_or_operand_is_reported() -> TestResult {
        let regex = "/\"/ // \" hidden";
        let cases: [(&str, &str); 12] = [
            ("let a = 1", ""),
            ("let foo = 1\nlet a = foo", ""),
            ("let x: Int? = 1\nlet a = x!", ""),
            ("func f() {}\nlet a = f()", ""),
            ("let a = [1]", ""),
            ("func f() {}", ""),
            ("let a = true", ""),
            ("let a: Int? = nil", ""),
            ("#if DEBUG", "#endif"),
            ("let a = \"\"\"\nx\n\"\"\"", ""),
            ("while true {\nbreak", "}"),
            ("switch 1 {\ncase 1:\nfallthrough", "default:\nbreak\n}"),
        ];
        for (before, after) in cases {
            let source = format!("{HEADER}{before}\n{regex}\n{after}\n");
            let fixture = Fixture::new(&bare(&["jackin-core"]))?;
            fixture.write(SWIFT_PATH, &source)?;
            assert_eq!(
                bare_slash_lines(&fixture)?,
                [line_of(&source, "hidden")],
                "{before:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn swift_bare_slash_that_is_not_spaced_infix_is_reported_at_its_line() -> TestResult {
        let body = r#"
let total = 4
let a = total/2 // adjacent
let b = total/2/1 // chained
let c = (total + 1)/2 // after-paren
func f(_ a: Int, _ b: String) {}
let x: Int? = 1
f(x!/2, "x/y") // after-postfix
let g = /"a"/ // bare-regex
let e = [1].map { $0/2 } // in-closure
"#;
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected: Vec<u32> = [
            "adjacent",
            "chained",
            "after-paren",
            "after-postfix",
            "bare-regex",
            "in-closure",
        ]
        .iter()
        .map(|tag| line_of(&source, tag))
        .collect();
        assert_eq!(bare_slash_lines(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn swift_spaced_infix_slash_is_accepted_and_comments_after_it_are_reported() -> TestResult {
        let body = r#"
let total = 4
let x = 1
let a = x / total / 2
var m = 1
m /= 2
let o = total
    / 2
let p = x /* inline */ / total / 2
let q = [1 /* block */, 2]
let s = "x/y" + "https://u" + "\(x / 2)"
let t = x / 2 // trailing
"#;
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        assert_eq!(bare_slash_lines(&fixture)?, Vec::<u32>::new());
        let expected = lines(
            CiStep::Comments,
            SWIFT_PATH,
            &source,
            &["inline", "block", "trailing"],
        );
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn swift_multiline_extended_regex_may_have_trailing_blanks_after_the_opener() -> TestResult {
        let source = format!(
            "{}let a = #/  \r\n  abc # not a comment\r\n/#\r\nlet b = #/\t\r\n  def\r\n/#  // after-tab\r\nlet c = 1 // after-crlf\r\n",
            HEADER.replace('\n', "\r\n")
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, SWIFT_PATH, 8),
                at(CiStep::Comments, SWIFT_PATH, 9)
            ]
        );
        Ok(())
    }

    #[test]
    fn swift_files_carry_no_shebang_and_a_byte_order_mark_is_stripped() -> TestResult {
        let dir = "apps/jackin-usage-macos/Sources/JackinUsage";
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(
            &format!("{dir}/Bare.swift"),
            "#!/usr/bin/env swift\nlet a = 1\n",
        )?;
        fixture.write(
            &format!("{dir}/Noted.swift"),
            "#!/usr/bin/env swift // note\nlet a = 1\n",
        )?;
        fixture.write(
            &format!("{dir}/Bom.swift"),
            &format!("\u{feff}{HEADER}let a = 1 // after-bom\n"),
        )?;
        fixture.write(
            &format!("{dir}/Late.swift"),
            &format!("{HEADER}#!/usr/bin/env swift\nlet a = 1\n"),
        )?;
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, &format!("{dir}/Bare.swift"), 1),
                at(CiStep::Comments, &format!("{dir}/Bom.swift"), 3),
                at(CiStep::Comments, &format!("{dir}/Late.swift"), 3),
                at(CiStep::Comments, &format!("{dir}/Noted.swift"), 1),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_swift_tools_version_directive_is_allowed_only_on_line_one() -> TestResult {
        let dir = "apps/jackin-usage-macos";
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(
            &format!("{dir}/Package.swift"),
            &format!("// swift-tools-version: 6.2\n{HEADER}let a = 1\n"),
        )?;
        fixture.write(
            &format!("{dir}/Late.swift"),
            &format!("{HEADER}// swift-tools-version: 6.2\nlet a = 1\n"),
        )?;
        fixture.write(
            &format!("{dir}/Note.swift"),
            &format!("// swift-tools-version: later\n{HEADER}let a = 1\n"),
        )?;
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, &format!("{dir}/Late.swift"), 3),
                at(CiStep::Comments, &format!("{dir}/Note.swift"), 1),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_swift_shebang_gets_its_own_message() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("scripts/Bare.swift", "#!/usr/bin/env swift\nlet a = 1\n")?;
        let violations = CommentsCheck.run(&fixture.repo()?);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(
            violations[0]
                .to_string()
                .contains("Swift files carry no shebang: delete line 1"),
            "{:?}",
            violations[0]
        );
        Ok(())
    }

    #[test]
    fn swift_extension_wins_over_the_dockerfile_name_and_ignores_case() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        for name in ["Dockerfile.swift", "a.SWIFT", "b.Swift"] {
            fixture.write(
                &format!("scripts/{name}"),
                &format!("{HEADER}let a = 1 // hidden\n"),
            )?;
        }
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, "scripts/Dockerfile.swift", 3),
                at(CiStep::Comments, "scripts/a.SWIFT", 3),
                at(CiStep::Comments, "scripts/b.Swift", 3),
            ]
        );
        Ok(())
    }

    #[test]
    fn swift_cr_only_and_crlf_endings_report_the_correct_line() -> TestResult {
        let body = "let a = 1 // first\nlet b = 2\nlet c = 3 // third\n";
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &format!("{HEADER}{body}").replace('\n', "\r"))?;
        fixture.write(
            "apps/jackin-usage-macos/Sources/JackinUsage/Crlf.swift",
            &format!("{HEADER}{body}").replace('\n', "\r\n"),
        )?;
        let crlf = "apps/jackin-usage-macos/Sources/JackinUsage/Crlf.swift";
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, crlf, 3),
                at(CiStep::Comments, crlf, 5),
                at(CiStep::Comments, SWIFT_PATH, 3),
                at(CiStep::Comments, SWIFT_PATH, 5),
            ]
        );
        Ok(())
    }

    #[test]
    fn swift_copyright_must_be_years_and_an_allowlisted_holder() -> TestResult {
        let tag = ["// SPDX-FileCopyrightText", ": "].concat();
        let license = ["// SPDX-License", "-Identifier: Apache-2.0"].concat();
        let valid = [
            "2026 Alexey Zhokhov",
            "2025-2026 Robin Ebers",
            "2026 Robin Ebers",
        ];
        let invalid = [
            "2026 Alexey Zhokhov TODO HIDDEN remove this note",
            "2026 X",
            "26 Alexey Zhokhov",
            "2026-27 Alexey Zhokhov",
            "Alexey Zhokhov",
            "2026  Alexey Zhokhov",
            "2026 Alexey Zhokhov Robin Ebers",
            "2026 Robin Ebers // note",
            "2026 alexey zhokhov",
        ];
        let rows: Vec<(&str, bool)> = valid
            .iter()
            .map(|value| (*value, true))
            .chain(invalid.iter().map(|value| (*value, false)))
            .collect();
        let mut source = format!("{license}\n");
        for (value, _) in &rows {
            source.push_str(&format!("{tag}{value}\n"));
        }
        source.push_str("let x = 1\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected: Vec<Found> = rows
            .iter()
            .enumerate()
            .filter(|(_, (_, ok))| !ok)
            .map(|(index, _)| {
                at(
                    CiStep::Comments,
                    SWIFT_PATH,
                    u32::try_from(index + 2).unwrap_or(u32::MAX),
                )
            })
            .collect();
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn generated_header_exemption_does_not_apply_to_swift() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(
            SWIFT_PATH,
            "// Not Generated by Velnor Actions, hand-written\nlet x = 1 // note\n",
        )?;
        fixture.write(
            "apps/jackin-usage-macos/Sources/JackinUsage/Gen.swift",
            "// Generated by Velnor Actions 0.1.71\n// body\nlet x = 1\n",
        )?;
        fixture.write(
            "tools/gen.sh",
            "# Generated by Velnor Actions 0.1.71\n# body\n",
        )?;
        let gen_path = "apps/jackin-usage-macos/Sources/JackinUsage/Gen.swift";
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, gen_path, 1),
                at(CiStep::Comments, gen_path, 2),
                at(CiStep::Comments, SWIFT_PATH, 1),
                at(CiStep::Comments, SWIFT_PATH, 2),
            ]
        );
        Ok(())
    }

    #[test]
    fn extensionless_files_with_one_of_the_six_exact_shell_shebangs_are_shell() -> TestResult {
        let shebangs = [
            ("sh", "#!/bin/sh"),
            ("bash", "#!/bin/bash"),
            ("env-sh", "#!/usr/bin/env sh"),
            ("env-bash", "#!/usr/bin/env bash"),
            ("zsh", "#!/bin/zsh"),
            ("env-zsh", "#!/usr/bin/env zsh"),
            ("trailing-blanks", "#!/bin/sh \t "),
        ];
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        for (name, shebang) in shebangs {
            fixture.write(
                &format!("scripts/{name}"),
                &format!("{shebang}\n{HASH_HEADER}echo \"a // b\"\n# note\n"),
            )?;
        }
        fixture.write(
            "scripts/bom-crlf",
            &format!("\u{feff}#!/bin/sh\n{HASH_HEADER}echo hi\n# note\n").replace('\n', "\r\n"),
        )?;
        let mut expected: Vec<Found> = shebangs
            .iter()
            .map(|(name, _)| at(CiStep::Comments, &format!("scripts/{name}"), 5))
            .collect();
        expected.push(at(CiStep::Comments, "scripts/bom-crlf", 5));
        expected.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    type Messages = Vec<(Option<u32>, String)>;

    fn check_messages(fixture: &Fixture) -> Result<Messages, Box<dyn Error>> {
        Ok(CommentsCheck
            .run(&fixture.repo()?)
            .into_iter()
            .map(|violation| (violation.line, violation.message))
            .collect())
    }

    const UNSUPPORTED_SHEBANGS: [&str; 26] = [
        "#!/usr/bin/env -P /x/sh swift",
        "#!/usr/bin/env -a sh swift",
        "#!/usr/bin/env -Pu swift sh",
        "#!/usr/bin/env -Sswift",
        "#!/usr/bin/env --split-string=swift",
        "#!/usr/bin/env -S 'swift -O'",
        "#!/usr/bin/env -S swift -O",
        "#!/usr/bin/env xcrun swift",
        "#!/usr/bin/xcrun --sdk macosx swift",
        "#!/usr/bin/env swift-sh",
        "#!/usr/bin/env swift",
        "#!/usr/bin/swift",
        "#!/usr/bin/env -S MODE=check swift",
        "#!/usr/bin/python3",
        "#!/usr/bin/env node",
        "#!/usr/bin/env bun",
        "#!/bin/dash",
        "#!/usr/bin/env -S bash -e",
        "#!/bin/sh -e",
        "#!/usr/bin/env  sh",
        "#! /bin/sh",
        "#!/bin/sh\u{a0}",
        "#!/BIN/SH",
        "#!/usr/bin/env sh # Generated by Velnor Actions",
        "#!/usr/bin/env -S",
        "#!",
    ];

    #[test]
    fn every_other_shebang_is_one_violation_at_line_one_and_is_never_lexed() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        let mut expected = Vec::new();
        for (index, shebang) in UNSUPPORTED_SHEBANGS.iter().enumerate() {
            let path = format!("scripts/tool-{index:02}");
            fixture.write(
                &path,
                &format!("{shebang}\nlet x = 1 // note\necho hi # note\n"),
            )?;
            expected.push(at(CiStep::Comments, &path, 1));
        }
        for (name, bytes) in [
            (
                "bom",
                "\u{feff}#!/usr/bin/env swift\n{HEADER}let a = 1 // hidden\n",
            ),
            (
                "crlf",
                "#!/usr/bin/env swift\r\n{HEADER}let a = 1 // hidden\r\n",
            ),
            ("cr", "#!/usr/bin/env swift\r{HEADER}let a = 1 // hidden\r"),
        ] {
            let path = format!("scripts/{name}");
            fixture.write(&path, &bytes.replace("{HEADER}", HEADER))?;
            expected.push(at(CiStep::Comments, &path, 1));
        }
        expected.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn a_sh_file_with_an_unsupported_shebang_is_a_comments_violation() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("scripts/tool.sh", "#!/usr/bin/env python3\nx=1\n")?;
        fixture.write("scripts/ok.sh", "#!/bin/bash\nx=1\n")?;
        assert_eq!(
            check_messages(&fixture)?,
            [(
                Some(1),
                "unsupported shebang: use one of the six allowed shell shebangs or delete line 1"
                    .to_owned()
            )]
        );
        Ok(())
    }

    #[test]
    fn the_unsupported_shebang_message_names_the_remedy() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("scripts/tool", "#!/usr/bin/env -P /x/sh swift\n")?;
        assert_eq!(
            check_messages(&fixture)?,
            [(
                Some(1),
                "unsupported shebang: give the file a known extension".to_owned()
            )]
        );
        Ok(())
    }

    #[test]
    fn swift_is_detected_only_by_its_extension() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(
            "scripts/tool.swift",
            &format!("{HEADER}let a = 1 // hidden\n"),
        )?;
        fixture.write("scripts/tool", "#!/usr/bin/env swift\nlet a = 1\n")?;
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, "scripts/tool", 1),
                at(CiStep::Comments, "scripts/tool.swift", 3),
            ]
        );
        Ok(())
    }

    #[test]
    fn extensionless_files_without_a_shebang_are_not_scanned() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("docs/notes", "# Heading\nlet a = 1 // note\n")?;
        fixture.write("docs/late", "echo hi\n#!/usr/bin/env swift\n# note\n")?;
        fixture.write("docs/empty", "")?;
        assert_eq!(run(&fixture)?, []);
        Ok(())
    }

    #[test]
    fn swift_multiline_string_opener_must_end_its_line() -> TestResult {
        let body = [
            "let a = \"\"\" // hidden-tq",
            "x",
            "\"\"\"",
            "let b = \"\"\"   ",
            "y",
            "\"\"\"",
            "let c = #\"\"\" // hidden-raw",
            "z",
            "\"\"\"#",
            "let d = #\"\"\"\t",
            "w",
            "\"\"\"#",
            "let e = \"\"\"",
            "ok // inside",
            "\"\"\"",
            "",
        ]
        .join("\n");
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let messages = check_messages(&fixture)?;
        let found: Vec<Option<u32>> = messages.iter().map(|(line, _)| *line).collect();
        let expected: Vec<Option<u32>> = ["let a", "let b", "let c", "let d"]
            .iter()
            .map(|tag| Some(line_of(&source, tag)))
            .collect();
        assert_eq!(found, expected);
        assert!(
            messages
                .iter()
                .all(|(_, text)| text.contains("cannot lex Swift with certainty")),
            "{messages:?}"
        );
        Ok(())
    }

    #[test]
    fn swift_lines_the_lexer_cannot_classify_are_reported_by_line() -> TestResult {
        let body = "
let b = #/abc
let c = \"unterminated
let d = `open
#!/usr/bin/env swift
let f = \"line\\
let g = 1
let h = 2
";
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let messages = check_messages(&fixture)?;
        let found: Vec<Option<u32>> = messages.iter().map(|(line, _)| *line).collect();
        let expected: Vec<Option<u32>> = ["let b", "let c", "let d", "#!/usr", "let f"]
            .iter()
            .map(|tag| Some(line_of(&source, tag)))
            .collect();
        assert_eq!(found, expected);
        assert!(
            messages
                .iter()
                .all(|(_, text)| text.contains("cannot lex Swift with certainty")),
            "{messages:?}"
        );
        Ok(())
    }

    #[test]
    fn swift_single_line_strings_end_at_a_newline_even_after_a_backslash() -> TestResult {
        let body = "\nlet a = \"abc\\\nlet b = 1 // after-continuation\n";
        let source = format!("{HEADER}{body}");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected = vec![
            at(CiStep::Comments, SWIFT_PATH, line_of(&source, "let a")),
            at(
                CiStep::Comments,
                SWIFT_PATH,
                line_of(&source, "after-continuation"),
            ),
        ];
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn swift_interpolation_nested_past_the_cap_is_a_violation_not_a_crash() -> TestResult {
        let source = format!("{HEADER}let x = {}\n", "\"\\(".repeat(20_000));
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let messages = check_messages(&fixture)?;
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].0, Some(line_of(&source, "let x")));
        assert!(messages[0].1.contains("cannot lex Swift with certainty"));
        Ok(())
    }

    #[test]
    fn swift_interpolation_nested_within_the_cap_is_lexed() -> TestResult {
        let nested = format!("{}1{}", "\"\\(".repeat(30), ")\"".repeat(30));
        let source = format!("{HEADER}let x = {nested} // within-cap\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let expected = lines(CiStep::Comments, SWIFT_PATH, &source, &["within-cap"]);
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn swift_unclosed_multiline_regex_is_one_violation_and_scans_the_file_once() -> TestResult {
        let source = format!("{HEADER}let a = #/\n{}", "#/\nx\n".repeat(20_000));
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &source)?;
        let messages = check_messages(&fixture)?;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, Some(line_of(&source, "let a")));
        Ok(())
    }

    const BINDINGS_PATH: &str = "apps/jackin-usage-macos/Sources/JackinUsageBindings";
    const BOLTFFI_MARKER: &str = "// Auto-generated by BoltFFI. Do not edit.";

    #[test]
    fn swift_files_with_a_boltffi_marker_are_checked_like_any_other() -> TestResult {
        let marked = format!("{BINDINGS_PATH}/jackin_usage.swift");
        let hand = format!("{BINDINGS_PATH}/Hand.swift");
        let source =
            format!("{BOLTFFI_MARKER}\n// swiftlint:disable all\nlet x = 1\n// hidden hand note\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(&marked, &source)?;
        fixture.write(&hand, "// hand-written note\nlet x = 1\n")?;
        let expected = vec![
            at(CiStep::Comments, &hand, 1),
            at(CiStep::Comments, &marked, 1),
            at(CiStep::Comments, &marked, 2),
            at(CiStep::Comments, &marked, 4),
        ];
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn spdx_header_lines_with_a_second_comment_are_reported() -> TestResult {
        let copyright = ["// SPDX-FileCopyrightText", ": 2026 Alexey Zhokhov"].concat();
        let license = ["// SPDX-License", "-Identifier: Apache-2.0"].concat();
        let swift = format!("{copyright} // swift-tail\n{license} /* swift-block */\nlet x = 1\n");
        let rust = format!("{copyright} // rust-tail\n{license} /* rust-block */\nfn f() {{}}\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(SWIFT_PATH, &swift)?;
        fixture.write("crates/jackin-core/src/lib.rs", &rust)?;
        let expected = vec![
            at(CiStep::Comments, SWIFT_PATH, 1),
            at(CiStep::Comments, SWIFT_PATH, 2),
            at(CiStep::Comments, "crates/jackin-core/src/lib.rs", 1),
            at(CiStep::Comments, "crates/jackin-core/src/lib.rs", 2),
        ];
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn spdx_license_must_be_an_expression_and_copyright_may_be_prose_without_a_comment()
    -> TestResult {
        let license = ["// SPDX-License", "-Identifier: "].concat();
        let copyright = ["// SPDX-FileCopyrightText", ": "].concat();
        let valid = [
            "Apache-2.0",
            "Apache-2.0 OR MIT",
            "(MIT OR Apache-2.0) AND BSD-3-Clause+",
            "GPL-2.0-only WITH Classpath-exception-2.0",
            "LicenseRef-Acme-1.0",
        ];
        let invalid = [
            "Apache-2.0 TODO: drop this",
            "Apache-2.0 drop this",
            "Apache-2.0  OR MIT",
            "Apache-2.0 OR",
            "OR MIT",
            "(MIT",
            "MIT)",
            "()",
            "MIT AND AND Apache-2.0",
            "MIT // note",
            "MIT /* note */",
        ];
        let prose_ok = [
            "2026 Acme https://acme.example",
            "2026 Acme (c) <dev@acme.example>",
        ];
        let prose_bad = ["2026 X // note", "2026 X /* note */", "2026 X ://ok // bad"];
        let mut source = String::new();
        let mut bad_lines = Vec::new();
        let mut swift_bad_lines = Vec::new();
        let mut line = 0;
        let rows = valid
            .iter()
            .map(|value| (&license, value, true))
            .chain(invalid.iter().map(|value| (&license, value, false)))
            .chain(prose_ok.iter().map(|value| (&copyright, value, true)))
            .chain(prose_bad.iter().map(|value| (&copyright, value, false)));
        for (tag, value, ok) in rows {
            line += 1;
            source.push_str(&format!("{tag}{value}\n"));
            if !ok {
                bad_lines.push(line);
            }
            if !ok || *tag == copyright {
                swift_bad_lines.push(line);
            }
        }
        source.push_str("fn f() {}\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("crates/jackin-core/src/lib.rs", &source)?;
        fixture.write(SWIFT_PATH, &source.replace("fn f() {}", "let x = 1"))?;
        let mut expected = Vec::new();
        for (path, bad) in [
            (SWIFT_PATH, &swift_bad_lines),
            ("crates/jackin-core/src/lib.rs", &bad_lines),
        ] {
            expected.extend(bad.iter().map(|n| at(CiStep::Comments, path, *n)));
        }
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn hash_spdx_headers_with_trailing_text_behave_as_before() -> TestResult {
        let toml = format!(
            "{HASH_HEADER}{}\nk = 1\n",
            ["# SPDX-License", "-Identifier: Apache-2.0 # tail"].concat()
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("config/extra.toml", &toml)?;
        assert_eq!(run(&fixture)?, []);
        Ok(())
    }

    #[test]
    fn non_rust_headers_directives_and_quoted_hashes_pass() -> TestResult {
        let toml = format!(
            "{HASH_HEADER}\nurl = \"http://h/#frag\"\nl = 'a # b'\n\"q # k\" = 1\ntext = \"\"\"\n# inside\nmore\n\"\"\"\n"
        );
        let shell = format!(
            "#!/usr/bin/env bash\n{HASH_HEADER}\necho \"a # b\"\necho 'a # b'\necho a#b\necho $# \"${{#1}}\"\n"
        );
        let dockerfile = format!(
            "# syntax=docker/dockerfile:1\n{HASH_HEADER}\nFROM scratch\nRUN echo \"a # b\"\n"
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("config/extra.toml", &toml)?;
        fixture.write("scripts/run.sh", &shell)?;
        fixture.write("images/Dockerfile", &dockerfile)?;
        fixture.write("images/construct.Dockerfile", &dockerfile)?;
        assert_eq!(run(&fixture)?, []);
        Ok(())
    }

    #[test]
    fn non_rust_hash_comments_and_misplaced_directives_are_reported() -> TestResult {
        let toml = format!("{HASH_HEADER}\n# alpha\nk = 1 # beta\n[t] # gamma\n");
        let shell = format!("#!/bin/sh\n{HASH_HEADER}\n# alpha\ncmd # beta\n#!/bin/bash\n");
        let dockerfile = format!(
            "# syntax=docker/dockerfile:1\n{HASH_HEADER}\nFROM scratch\n# alpha\n# syntax=docker/dockerfile:1.7\n"
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("config/extra.toml", &toml)?;
        fixture.write("scripts/run.sh", &shell)?;
        fixture.write("images/Dockerfile", &dockerfile)?;
        let mut expected = lines(
            CiStep::Comments,
            "config/extra.toml",
            &toml,
            &["# alpha", "beta", "gamma"],
        );
        expected.extend(lines(
            CiStep::Comments,
            "images/Dockerfile",
            &dockerfile,
            &["# alpha", "dockerfile:1.7"],
        ));
        expected.extend(lines(
            CiStep::Comments,
            "scripts/run.sh",
            &shell,
            &["# alpha", "beta", "#!/bin/bash"],
        ));
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn build_output_and_unscanned_file_types_are_skipped() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.remove(".gitignore")?;
        fixture.write("target/debug/gen.rs", "fn f() {} // c\n")?;
        fixture.write("target/x.toml", "# c\n")?;
        fixture.write("docs/page.md", "# Heading\n")?;
        fixture.write(".github/workflows/ci.yml", "# note\n")?;
        fixture.write("scripts/real.sh", "# real\n")?;
        assert_eq!(run(&fixture)?, [at(CiStep::Comments, "scripts/real.sh", 1)]);
        Ok(())
    }

    #[test]
    fn generated_exemption_needs_the_velnor_header_on_line_one_in_any_path() -> TestResult {
        let header =
            "# Generated by Velnor Actions 0.1.71; edit .velnor/config.toml and regenerate.";
        let generated = text(&[header, "# body note", "echo \"${#v}\""]);
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(".github/scripts/gen.sh", &generated)?;
        fixture.write("tools/gen.sh", &generated)?;
        fixture.write(
            ".github/scripts/deploy.sh",
            &text(&["# hand written note", "echo hi"]),
        )?;
        fixture.write(
            ".github/scripts/late.sh",
            &text(&["#!/bin/sh", header, "# body note"]),
        )?;
        fixture.write("scripts/almost.sh", "# Generated by hand\n")?;
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, ".github/scripts/deploy.sh", 1),
                at(CiStep::Comments, ".github/scripts/late.sh", 2),
                at(CiStep::Comments, ".github/scripts/late.sh", 3),
                at(CiStep::Comments, "scripts/almost.sh", 1),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_first_line_velnor_header_exempts_only_the_comment_step() -> TestResult {
        let generated_path = "crates/jackin-tui/src/generated.rs";
        let hand_path = "crates/jackin-tui/src/hand.rs";
        let generated = text(&[
            "// Generated by Velnor Actions 0.1.71",
            "// body note",
            "use tonic::Channel;",
            "use reqwest::Client;",
            "use ratatui::widgets::Paragraph;",
            "fn f() {",
            "    let _ = std::process::Command::new(\"docker\");",
            "    let _ = \"JACKIN_NO_MOTION\";",
            "}",
            "#[error(\"{name:?}\")]",
            "struct Bad;",
        ]);
        let hand = text(&[
            "// hand written",
            "// Generated by Velnor Actions",
            "#[error(\"{name:?}\")]",
            "struct Hand;",
        ]);
        let fixture = Fixture::new(&bare(&["jackin-tui"]))?;
        fixture.write(generated_path, &generated)?;
        fixture.write(hand_path, &hand)?;
        let repo = fixture.repo()?;
        let on = |violations: Vec<Violation>, path: &str| -> Vec<Found> {
            summary(&violations)
                .into_iter()
                .filter(|found| found.1 == path)
                .collect()
        };
        assert_eq!(
            summary(&CommentsCheck.run(&repo)),
            [
                at(CiStep::Comments, hand_path, line_of(&hand, "hand written")),
                at(CiStep::Comments, hand_path, line_of(&hand, "Actions")),
            ]
        );
        assert_eq!(
            summary(&ErrorsCheck.run(&repo)),
            [
                at(
                    CiStep::Errors,
                    generated_path,
                    line_of(&generated, "{name:?}")
                ),
                at(CiStep::Errors, hand_path, line_of(&hand, "{name:?}")),
            ]
        );
        assert_eq!(
            on(LayersCheck.run(&repo), generated_path),
            [
                at(CiStep::Layers, generated_path, line_of(&generated, "tonic")),
                at(
                    CiStep::Layers,
                    generated_path,
                    line_of(&generated, "reqwest")
                ),
            ]
        );
        assert_eq!(
            summary(&ContainersCheck.run(&repo)),
            [at(
                CiStep::Containers,
                generated_path,
                line_of(&generated, "docker")
            )]
        );
        assert_eq!(
            summary(&ScreenCheck::production().run(&repo)),
            [
                at(
                    CiStep::Screen,
                    generated_path,
                    line_of(&generated, "ratatui")
                ),
                at(
                    CiStep::Screen,
                    generated_path,
                    line_of(&generated, "docker")
                ),
            ]
        );
        Ok(())
    }

    #[test]
    fn spdx_lines_must_carry_a_known_tag_and_a_value() -> TestResult {
        let empty_copyright = ["// SPDX-FileCopyrightText", ":"].concat();
        let blank_license = ["// SPDX-License-Identifier", ":   "].concat();
        let rust = format!(
            "{HEADER}// SPDX-this is a free form comment\n{empty_copyright}\n{blank_license}\n// SPDX-Notes: not a tag\nfn f() {{}}\n"
        );
        let empty_hash = ["# SPDX-License-Identifier", ":"].concat();
        let toml = format!("{HASH_HEADER}# SPDX-this is free form\n{empty_hash}\nk = 1\n");
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("crates/jackin-core/src/lib.rs", &rust)?;
        fixture.write("config/extra.toml", &toml)?;
        let rust_path = "crates/jackin-core/src/lib.rs";
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, "config/extra.toml", 3),
                at(CiStep::Comments, "config/extra.toml", 4),
                at(CiStep::Comments, rust_path, 3),
                at(CiStep::Comments, rust_path, 4),
                at(CiStep::Comments, rust_path, 5),
                at(CiStep::Comments, rust_path, 6),
            ]
        );
        Ok(())
    }

    #[test]
    fn shell_heredoc_bodies_are_skipped_and_the_code_after_them_is_scanned() -> TestResult {
        let shell = text(&[
            "#!/bin/sh",
            "cat <<EOF2",
            "it's a heredoc",
            "# inside body",
            "EOF2",
            "echo 'a # b'",
            "cat <<-DASH",
            "\tit's tabbed",
            "\t# tab body",
            "\tDASH",
            "echo \"x # y\"",
            "cat <<'QUOTED'",
            "don't # body",
            "QUOTED",
            "cat <<\"DQ\"",
            "# dq body \"",
            "DQ",
            "cat <<EOF3 # opener note",
            "body 3",
            "EOF3",
            "cat <<< \"it's\"",
            "# after herestring",
            "echo done # trailing note",
        ]);
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("scripts/run.sh", &shell)?;
        assert_eq!(
            run(&fixture)?,
            [
                at(CiStep::Comments, "scripts/run.sh", 18),
                at(CiStep::Comments, "scripts/run.sh", 22),
                at(CiStep::Comments, "scripts/run.sh", 23),
            ]
        );
        Ok(())
    }

    #[test]
    fn shell_arithmetic_shift_is_not_a_heredoc() -> TestResult {
        let shell = text(&[
            "#!/bin/sh",
            "x=$((1<<2))",
            "y=$(( ((1 + 2)) << 3 ))",
            "echo \"$x\" \"$y\" # note one",
            "# note two",
            "z=$(( 1 << 4 )) # note three",
            "cat <<EOF",
            "# inside the heredoc body",
            "EOF",
            "echo done # note four",
        ]);
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("scripts/arith.sh", &shell)?;
        assert_eq!(
            run(&fixture)?,
            [4, 5, 6, 10].map(|line| at(CiStep::Comments, "scripts/arith.sh", line))
        );
        Ok(())
    }

    #[test]
    fn shell_backtick_starts_a_word() -> TestResult {
        let shell = text(&["#!/bin/sh", "x=`# alpha", "echo y`", "echo a#b `echo c#d`"]);
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("scripts/sub.sh", &shell)?;
        assert_eq!(run(&fixture)?, [at(CiStep::Comments, "scripts/sub.sh", 2)]);
        Ok(())
    }

    #[test]
    fn dockerfile_variants_and_shebang_scripts_are_scanned() -> TestResult {
        let dev = format!("# syntax=docker/dockerfile:1\n{HASH_HEADER}FROM scratch\n# c3 note\n");
        let plain = format!("{HASH_HEADER}FROM scratch\n# note\n");
        let start = format!(
            "#!/bin/sh\n{HASH_HEADER}echo \"a # b\"\n# supervisor note\necho $# \"${{#1}}\"\n"
        );
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write("images/Dockerfile.dev", &dev)?;
        fixture.write("images/Containerfile", &plain)?;
        fixture.write("images/role.Containerfile", &plain)?;
        fixture.write("crates/jackin-image/assets/jackin-start", &start)?;
        fixture.write("bin/tool", "#!/usr/bin/env bash\necho \"a # b\"\n")?;
        fixture.write("docs/notes", "# Heading\n")?;
        fixture.write("docs/late", "echo hi\n#!/bin/sh\n# note\n")?;
        let mut expected = lines(
            CiStep::Comments,
            "crates/jackin-image/assets/jackin-start",
            &start,
            &["supervisor note"],
        );
        expected.extend(lines(
            CiStep::Comments,
            "images/Containerfile",
            &plain,
            &["# note"],
        ));
        expected.extend(lines(
            CiStep::Comments,
            "images/Dockerfile.dev",
            &dev,
            &["c3 note"],
        ));
        expected.extend(lines(
            CiStep::Comments,
            "images/role.Containerfile",
            &plain,
            &["# note"],
        ));
        assert_eq!(run(&fixture)?, expected);
        Ok(())
    }

    #[test]
    fn open_ignores_binary_files_without_a_shebang() -> TestResult {
        let bytes = [0xff, 0xfe, 0x00, b'#', b'!'];
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write_bytes("assets/blob", &bytes)?;
        fixture.write_bytes("assets/pic.png", &bytes)?;
        assert_eq!(run(&fixture)?, []);
        Ok(())
    }
}

mod layers {
    use super::*;

    fn run(specs: &Specs, files: &[(&str, &str)]) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(specs)?;
        for (path, text) in files {
            fixture.write(path, text)?;
        }
        Ok(LayersCheck.run(&fixture.repo()?))
    }

    #[test]
    fn d14_graph_with_inheritance_and_external_crates_passes() -> TestResult {
        assert_eq!(summary(&run(&d14(), &[])?), []);
        Ok(())
    }

    #[test]
    fn edges_outside_the_row_are_reported() -> TestResult {
        use Dep::{Dev, Normal};
        let mut specs = d14();
        add(&mut specs, "jackin-image", Normal("jackin-openshell"));
        add(&mut specs, "jackin-openshell", Normal("jackin-image"));
        add(&mut specs, "jackin-core", Normal("jackin-session"));
        add(&mut specs, "jackin-session", Normal("jackin-usage"));
        add(&mut specs, "jackin", Normal("jackin-usage-provider-codex"));
        add(&mut specs, "jackin-xtask", Normal("jackin-tui"));
        add(&mut specs, "jackin-tui", Normal("jackin-testkit"));
        add(&mut specs, "jackin-image", Dev("jackin-session"));
        let violations = run(&specs, &[])?;
        let expected: Vec<Found> = [
            "jackin-core",
            "jackin-image",
            "jackin-image",
            "jackin-openshell",
            "jackin-session",
            "jackin-tui",
            "jackin-xtask",
            "jackin",
        ]
        .iter()
        .map(|member| manifest_found(CiStep::Layers, member))
        .collect();
        assert_eq!(summary(&violations), expected);
        assert_messages(
            &violations,
            &[
                &["jackin-core", "jackin-session"],
                &["jackin-image", "jackin-openshell"],
                &["jackin-image", "jackin-session"],
                &["jackin-openshell", "jackin-image"],
                &["jackin-session", "jackin-usage"],
                &["jackin-tui", "jackin-testkit"],
                &["jackin-xtask", "jackin-tui"],
                &["jackin", "jackin-usage-provider-codex"],
            ],
        );
        Ok(())
    }

    #[test]
    fn gateway_crates_in_manifests_outside_openshell_are_reported() -> TestResult {
        use Dep::{Dev, Normal, Renamed};
        let mut specs = d14();
        add(&mut specs, "jackin-core", Normal("tonic"));
        add(&mut specs, "jackin-image", Dev("openshell-policy"));
        add(&mut specs, "jackin-session", Normal("russh"));
        add(&mut specs, "jackin-tui", Normal("openshell-sdk"));
        add(&mut specs, "jackin-testkit", Renamed("grpc", "tonic-prost"));
        add(&mut specs, "jackin", Normal("openshell-core"));
        add(&mut specs, "jackin-xtask", Normal("russh-sftp"));
        add(&mut specs, "jackin-openshell", Normal("tonic-prost"));
        add(&mut specs, "jackin-openshell", Normal("russh-sftp"));
        add(&mut specs, "jackin-openshell", Normal("openshell-core"));
        add(&mut specs, "jackin-session", Normal("tonicity"));
        add(&mut specs, "jackin-session", Normal("russhound"));
        let violations = run(&specs, &[])?;
        let expected: Vec<Found> = [
            "jackin-core",
            "jackin-image",
            "jackin-session",
            "jackin-testkit",
            "jackin-tui",
            "jackin-xtask",
            "jackin",
        ]
        .iter()
        .map(|member| manifest_found(CiStep::Layers, member))
        .collect();
        assert_eq!(summary(&violations), expected);
        assert_messages(
            &violations,
            &[
                &["jackin-core", "tonic"],
                &["jackin-image", "openshell-policy"],
                &["jackin-session", "russh"],
                &["jackin-testkit", "tonic-prost"],
                &["jackin-tui", "openshell-sdk"],
                &["jackin-xtask", "russh-sftp"],
                &["jackin", "openshell-core"],
            ],
        );
        assert!(!violations[3].message.contains("grpc"));
        Ok(())
    }

    #[test]
    fn gateway_crate_imports_in_source_outside_openshell_are_reported() -> TestResult {
        let gateway = "use openshell_sdk::Client;\n";
        let net = "fn connect() {\n    let _ = russh::client::connect;\n}\n";
        let channel = "use tonic::{Status, transport::Channel};\n";
        let prost = "use tonic_prost::Message;\n";
        let sftp = "fn f() { let _ = russh_sftp::client::SftpSession::new; }\n";
        let core = "use openshell_core::Thing;\n";
        let adapter = "use openshell_policy::Policy;\nuse openshell_sdk::Client;\nuse russh::client;\nuse tonic::Status;\nuse tonic_prost::Message;\nuse russh_sftp::client;\nuse openshell_core::Thing;\n";
        let quoted = "fn docs() {\n    let normal = \"use openshell_sdk::Client;\";\n    let raw = r#\"use openshell_sdk::Client;\"#;\n    let tonic_status = 1;\n    tonicity::run();\n    openshellfish::run();\n    crate::tonic_helpers::f();\n}\n";
        let violations = run(
            &d14(),
            &[
                ("crates/jackin-session/src/gw.rs", gateway),
                ("crates/jackin-image/src/net.rs", net),
                ("crates/jackin/src/m.rs", channel),
                ("crates/jackin-tui/src/p.rs", prost),
                ("crates/jackin-core/src/s.rs", sftp),
                ("crates/jackin-testkit/src/o.rs", core),
                ("crates/jackin-openshell/src/lib.rs", adapter),
                ("crates/jackin-session/src/doc.rs", quoted),
            ],
        )?;
        let expected = vec![
            at(CiStep::Layers, "crates/jackin-core/src/s.rs", 1),
            at(
                CiStep::Layers,
                "crates/jackin-image/src/net.rs",
                line_of(net, "russh"),
            ),
            at(CiStep::Layers, "crates/jackin-session/src/gw.rs", 1),
            at(CiStep::Layers, "crates/jackin-testkit/src/o.rs", 1),
            at(CiStep::Layers, "crates/jackin-tui/src/p.rs", 1),
            at(CiStep::Layers, "crates/jackin/src/m.rs", 1),
        ];
        assert_eq!(summary(&violations), expected);
        assert_messages(
            &violations,
            &[
                &["jackin-core", "russh"],
                &["jackin-image", "russh"],
                &["jackin-session", "openshell"],
                &["jackin-testkit", "openshell"],
                &["jackin-tui", "tonic"],
                &["jackin", "tonic"],
            ],
        );
        Ok(())
    }

    #[test]
    fn usage_edges_outside_the_rows_are_reported() -> TestResult {
        use Dep::{Dev, Normal};
        let mut specs = d14();
        add(&mut specs, "jackin-usage", Normal("jackin-openshell"));
        add(&mut specs, "jackin-usage", Normal("jackin-session"));
        add(
            &mut specs,
            "jackin-usage-provider-codex",
            Normal("jackin-core"),
        );
        add(
            &mut specs,
            "jackin-usage-provider-claude",
            Normal("jackin-usage"),
        );
        add(
            &mut specs,
            "jackin-usage-provider-core",
            Normal("jackin-usage-provider-codex"),
        );
        add(
            &mut specs,
            "jackin-tui",
            Normal("jackin-usage-provider-core"),
        );
        add(&mut specs, "jackin", Normal("jackin-usage-provider-core"));
        add(
            &mut specs,
            "jackin-usage-provider-kimi",
            Dev("jackin-session"),
        );
        let violations = run(&specs, &[])?;
        let expected: Vec<Found> = [
            "jackin-tui",
            "jackin-usage-provider-claude",
            "jackin-usage-provider-codex",
            "jackin-usage-provider-core",
            "jackin-usage-provider-kimi",
            "jackin-usage",
            "jackin-usage",
            "jackin",
        ]
        .iter()
        .map(|member| manifest_found(CiStep::Layers, member))
        .collect();
        assert_eq!(summary(&violations), expected);
        assert_messages(
            &violations,
            &[
                &["jackin-tui", "jackin-usage"],
                &["jackin-usage-provider-claude", "jackin-usage"],
                &["jackin-usage-provider-codex", "jackin-core"],
                &["jackin-usage-provider-core", "jackin-usage-provider-codex"],
                &["jackin-usage-provider-kimi", "jackin-session"],
                &["jackin-usage", "jackin-openshell"],
                &["jackin-usage", "jackin-session"],
                &["jackin", "jackin-usage-provider-core"],
            ],
        );
        Ok(())
    }

    #[test]
    fn usage_edges_inside_the_rows_pass() -> TestResult {
        assert_eq!(summary(&run(&d14(), &[])?), []);
        Ok(())
    }

    #[test]
    fn reqwest_in_a_manifest_outside_the_http_owner_is_reported() -> TestResult {
        use Dep::{Dev, Normal};
        let mut specs = d14();
        add(&mut specs, "jackin-session", Normal("reqwest"));
        add(&mut specs, "jackin-image", Dev("reqwest"));
        let violations = run(&specs, &[])?;
        assert_eq!(
            summary(&violations),
            [
                manifest_found(CiStep::Layers, "jackin-image"),
                manifest_found(CiStep::Layers, "jackin-session"),
            ]
        );
        assert_messages(
            &violations,
            &[
                &["jackin-image", "reqwest", "jackin-usage-provider-core"],
                &["jackin-session", "reqwest", "jackin-usage-provider-core"],
            ],
        );
        Ok(())
    }

    #[test]
    fn reqwest_imports_in_source_outside_the_http_owner_are_reported() -> TestResult {
        let group = "use reqwest::{Client, StatusCode};\n";
        let path = "fn f() {\n    let _client = reqwest::Client::new();\n}\n";
        let extern_crate = "extern crate reqwest;\n";
        let in_macro = "fn f() {\n    wrap!(reqwest::get(\"x\"));\n}\n";
        let owner = "use reqwest::Client;\nfn f() { let _ = reqwest::get(\"x\"); }\n";
        let quiet = "fn docs() {\n    let text = \"use reqwest::Client;\";\n    let raw = r#\"reqwest::Client\"#;\n    reqwest_helper::run();\n    crate::reqwest_stub::f();\n}\n";
        let violations = run(
            &d14(),
            &[
                ("crates/jackin-session/src/a.rs", group),
                ("crates/jackin-image/src/b.rs", path),
                ("crates/jackin-core/src/c.rs", extern_crate),
                ("crates/jackin-tui/src/d.rs", in_macro),
                ("crates/usage/jackin-usage-provider-core/src/lib.rs", owner),
                ("crates/jackin-testkit/src/q.rs", quiet),
            ],
        )?;
        let expected = vec![
            at(CiStep::Layers, "crates/jackin-core/src/c.rs", 1),
            at(
                CiStep::Layers,
                "crates/jackin-image/src/b.rs",
                line_of(path, "reqwest"),
            ),
            at(CiStep::Layers, "crates/jackin-session/src/a.rs", 1),
            at(
                CiStep::Layers,
                "crates/jackin-tui/src/d.rs",
                line_of(in_macro, "reqwest"),
            ),
        ];
        assert_eq!(summary(&violations), expected);
        assert_messages(
            &violations,
            &[
                &["jackin-core", "reqwest"],
                &["jackin-image", "reqwest"],
                &["jackin-session", "reqwest"],
                &["jackin-tui", "reqwest"],
            ],
        );
        Ok(())
    }

    #[test]
    fn aliased_uses_and_extern_crates_outside_the_owner_are_reported() -> TestResult {
        let gateway_alias = "use openshell_sdk as sdk;\n";
        let gateway_extern = "extern crate openshell_sdk;\n";
        let reqwest_alias = "use reqwest as r;\n";
        let reqwest_extern = "extern crate reqwest;\n";
        let violations = run(
            &d14(),
            &[
                ("crates/jackin-session/src/a.rs", gateway_alias),
                ("crates/jackin-image/src/b.rs", gateway_extern),
                ("crates/jackin-core/src/c.rs", reqwest_alias),
                ("crates/jackin-tui/src/d.rs", reqwest_extern),
            ],
        )?;
        let expected = vec![
            at(CiStep::Layers, "crates/jackin-core/src/c.rs", 1),
            at(CiStep::Layers, "crates/jackin-image/src/b.rs", 1),
            at(CiStep::Layers, "crates/jackin-session/src/a.rs", 1),
            at(CiStep::Layers, "crates/jackin-tui/src/d.rs", 1),
        ];
        assert_eq!(summary(&violations), expected);
        assert_messages(
            &violations,
            &[
                &["jackin-core", "reqwest"],
                &["jackin-image", "openshell"],
                &["jackin-session", "openshell"],
                &["jackin-tui", "reqwest"],
            ],
        );
        Ok(())
    }

    #[test]
    fn member_without_a_row_is_reported() -> TestResult {
        let mut specs = d14();
        specs.push(("jackin-newcrate", vec![Dep::Normal("serde")]));
        let violations = run(&specs, &[])?;
        assert_eq!(
            summary(&violations),
            [manifest_found(CiStep::Layers, "jackin-newcrate")]
        );
        assert_messages(&violations, &[&["jackin-newcrate"]]);
        Ok(())
    }
}

mod expose {
    use super::*;

    fn run(files: &[(&str, &str)]) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(&d14())?;
        for (path, text) in files {
            fixture.write(path, text)?;
        }
        Ok(LayersCheck.run(&fixture.repo()?))
    }

    #[test]
    fn expose_calls_outside_the_allowlist_are_reported_at_their_line() -> TestResult {
        let source = "fn f(secret: &Secret) {\n    let _text = secret.expose();\n    let _bytes = SecretBytes::expose(&secret);\n}\n";
        let path = "crates/usage/jackin-usage/src/cache.rs";
        let violations = run(&[(path, source)])?;
        assert_eq!(
            summary(&violations),
            [at(CiStep::Layers, path, 2), at(CiStep::Layers, path, 3)]
        );
        assert_messages(
            &violations,
            &[
                &["Secret::expose", "allowlist"],
                &["Secret::expose", "allowlist"],
            ],
        );
        Ok(())
    }

    #[test]
    fn expose_calls_in_the_allowlisted_credential_file_pass() -> TestResult {
        let source = "fn f(secret: &Secret) {\n    let _text = secret.expose();\n    let _bytes = SecretBytes::expose(&secret);\n}\n";
        let violations = run(&[("crates/usage/jackin-usage/src/credential.rs", source)])?;
        assert_eq!(summary(&violations), []);
        Ok(())
    }

    #[test]
    fn expose_in_strings_and_definitions_is_not_a_call() -> TestResult {
        let source = "impl Secret {\n    pub fn expose(&self) -> &str { &self.0 }\n}\nfn docs() {\n    let a = \"secret.expose()\";\n    let b = r#\"secret.expose()\"#;\n    let expose = 1;\n}\n";
        let violations = run(&[("crates/usage/jackin-usage/src/model.rs", source)])?;
        assert_eq!(summary(&violations), []);
        Ok(())
    }

    #[test]
    fn expose_calls_under_a_tests_directory_pass() -> TestResult {
        let source = "fn f(secret: &Secret) {\n    let _text = secret.expose();\n}\n";
        let violations = run(&[("crates/usage/jackin-usage/tests/usage/secrets.rs", source)])?;
        assert_eq!(summary(&violations), []);
        Ok(())
    }
}

mod containers {
    use super::*;

    const MEMBERS: [&str; 6] = [
        "jackin-core",
        "jackin-image",
        "jackin-session",
        "jackin-testkit",
        "jackin-tui",
        "jackin",
    ];

    fn run(files: &[(&str, &str)]) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&MEMBERS))?;
        for (path, text) in files {
            fixture.write(path, text)?;
        }
        Ok(ContainersCheck.run(&fixture.repo()?))
    }

    #[test]
    fn permitted_docker_use_and_look_alikes_pass() -> TestResult {
        let engine = text(&[
            "use jackin_core::{DockerSubcommand, Program};",
            "use jackin_core::Program as P;",
            "use jackin_core::Program::Docker;",
            "use jackin_core::Program::*;",
            "type P2 = Program;",
            "fn specs(build: &Build, args: Vec<String>) {",
            "    let a = ProcessSpec { program: Program::Docker(DockerSubcommand::BuildxBuild), args: build.args.clone() };",
            "    let b = ProcessSpec { program: Program::Docker(DockerSubcommand::BuildxCreate), args };",
            "    let c = ProcessSpec::new(Program::Docker(DockerSubcommand::Push), args);",
            "    let d = ProcessSpec { program: P::Docker(DockerSubcommand::ImageInspect), args: vec![\"--tag\".to_owned(), \"run\".to_owned()] };",
            "}",
        ]);
        let program = text(&[
            "pub enum Program { Docker(DockerSubcommand), Git }",
            "pub enum DockerSubcommand { Push }",
            "pub type Alias = Program;",
            "impl Program {",
            "    fn binary(self) -> &'static str {",
            "        match self { Self::Docker(_) => \"docker\", Self::Git => \"git\" }",
            "    }",
            "}",
            "fn wrap(sub: DockerSubcommand) -> Program { Program::Docker(sub) }",
        ]);
        let testkit = text(&[
            "use jackin_core::{DockerSubcommand, Program};",
            "fn fake(spec: &ProcessSpec) -> u8 {",
            "    match spec.program { Program::Docker(DockerSubcommand::Push) => 1, Program::Docker(_) => 2, _ => 0 }",
            "}",
        ]);
        let host = text(&[
            "use jackin_core::Program;",
            "use jackin_core::Program::{Git, Ssh};",
            "use jackin_core::ProgramRun as Run;",
            "use jackin_testkit::ScriptedProgram;",
            "use std::process::Command as Cmd;",
            "use clap::Command as Cli;",
            "type Run = ProgramRun;",
            "fn host(name: &str) {",
            "    let a = ProcessSpec { program: Program::Openshell, args: vec![\"sandbox\".to_owned(), \"run\".to_owned()] };",
            "    let b = ProcessSpec { program: Program::Git, args: vec![\"push\".to_owned()] };",
            "    let c = ProcessSpec { program: Program::Ssh, args: vec![\"run\".to_owned()] };",
            "    let d = ProcessSpec { program: Program::Op, args: vec![\"read\".to_owned()] };",
            "    let e = Command::new(\"git\");",
            "    let f = Command::new(\"jackin\");",
            "    let i = Cmd::new(\"git\");",
            "    let j = Cli::new(name);",
            "    let g = ScriptedProgram::Docker;",
            "    let h = MyDockerSubcommand::default();",
            "    tracing::info!(\"docker ready, container stopped, podman absent\");",
            "    let container = 1;",
            "    let s = \"Command::new(\\\"docker\\\")\";",
            "    let t = r#\"Program::Docker(DockerSubcommand::Push) use jackin_core::Program as P;\"#;",
            "}",
            "fn docker_args() {}",
        ]);
        let violations = run(&[
            ("crates/jackin-image/src/engine.rs", &engine),
            ("crates/jackin-core/src/program.rs", &program),
            ("crates/jackin-testkit/src/host.rs", &testkit),
            ("crates/jackin-session/src/host.rs", &host),
        ])?;
        assert_eq!(summary(&violations), []);
        Ok(())
    }

    #[test]
    fn docker_program_and_subcommand_type_outside_the_allowed_crates_are_reported() -> TestResult {
        let session = text(&[
            "fn f(sub: Sub, args: Vec<String>) {",
            "    let spec = ProcessSpec { program: Program::Docker(sub), args };",
            "    let q = jackin_core::Program::Docker(sub);",
            "}",
            "fn typed(sub: DockerSubcommand) {}",
            "use jackin_core::DockerSubcommand;",
        ]);
        let tui = text(&[
            "fn m(s: Spec) -> u8 {",
            "    match s.program {",
            "        Program::Docker(_) => 1,",
            "        _ => 0,",
            "    }",
            "}",
        ]);
        let binary = text(&[
            "fn g(s: Spec) {",
            "    if let Program::Docker(sub) = s.program {}",
            "}",
        ]);
        let violations = run(&[
            ("crates/jackin-session/src/a.rs", &session),
            ("crates/jackin-tui/src/b.rs", &tui),
            ("crates/jackin/src/c.rs", &binary),
        ])?;
        assert_eq!(
            summary(&violations),
            [
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 2),
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 3),
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 5),
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 6),
                at(CiStep::Containers, "crates/jackin-tui/src/b.rs", 3),
                at(CiStep::Containers, "crates/jackin/src/c.rs", 2),
            ]
        );
        assert_messages(
            &violations,
            &[
                &["Program::Docker", "jackin-image"],
                &["Program::Docker"],
                &["DockerSubcommand"],
                &["DockerSubcommand"],
                &["Program::Docker"],
                &["Program::Docker"],
            ],
        );
        Ok(())
    }

    #[test]
    fn aliases_and_globs_that_hide_program_docker_are_reported() -> TestResult {
        let gateway = text(&[
            "use jackin_core::Program as P;",
            "use jackin_core::Program::Docker;",
            "use jackin_core::Program::*;",
            "use jackin_core::Program::{Docker as D, Git};",
            "use jackin_core::{Program as Q, Secret};",
            "use jackin_core::Program;",
            "use jackin_core::Program::{Git, Ssh};",
            "use jackin_core::ProgramRun as Run;",
            "use jackin_testkit::ScriptedProgram::*;",
        ]);
        let violations = run(&[("crates/jackin-session/src/gw.rs", &gateway)])?;
        assert_eq!(
            summary(&violations),
            (1..=5)
                .map(|line| at(CiStep::Containers, "crates/jackin-session/src/gw.rs", line))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    #[test]
    fn braced_program_self_aliases_shell_scripts_and_podman_remote_are_reported() -> TestResult {
        let braced = text(&[
            "use jackin_core::Program::{self as P};",
            "fn f(sub: Sub) { let d = P::Docker(sub); }",
        ]);
        let shell = text(&[
            "fn g() {",
            "    let a = Command::new(\"sh\").args([\"-c\", \"docker run --rm alpine\"]);",
            "    let ok = Command::new(\"sh\").args([\"-c\", \"echo hi\"]);",
            "}",
        ]);
        let remote = text(&[
            "fn h() {",
            "    let r = Command::new(\"podman-remote\");",
            "}",
        ]);
        let allowed = text(&[
            "use jackin_core::Program::{self as P};",
            "fn a(sub: Sub) -> Program { P::Docker(sub) }",
        ]);
        let violations = run(&[
            ("crates/jackin-session/src/a.rs", &braced),
            ("crates/jackin-session/src/b.rs", &shell),
            ("crates/jackin-session/src/c.rs", &remote),
            ("crates/jackin-image/src/d.rs", &allowed),
        ])?;
        assert_eq!(
            summary(&violations),
            [
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 1),
                at(CiStep::Containers, "crates/jackin-session/src/b.rs", 2),
                at(CiStep::Containers, "crates/jackin-session/src/c.rs", 2),
            ]
        );
        assert_messages(
            &violations,
            &[
                &["Program as", "Program::Docker"],
                &["shell", "-c"],
                &["podman-remote"],
            ],
        );
        Ok(())
    }

    #[test]
    fn docker_started_outside_jackin_image_is_reported() -> TestResult {
        let core = "fn b() {\n    let c = std::process::Command::new(\"docker\");\n}\n";
        let binary = "fn c() {\n    let a = tokio::process::Command::new(\"docker\");\n    let b = Command::new(\n        \"docker\",\n    );\n    let c = Command::new(\"/usr/local/bin/docker\");\n}\n";
        let image = "fn d() {\n    let d = Command::new(\"docker\");\n}\n";
        let violations = run(&[
            ("crates/jackin-core/src/b.rs", core),
            ("crates/jackin/src/c.rs", binary),
            ("crates/jackin-image/src/d.rs", image),
        ])?;
        let mut expected = lines(
            CiStep::Containers,
            "crates/jackin-core/src/b.rs",
            core,
            &["let c"],
        );
        expected.extend(lines(
            CiStep::Containers,
            "crates/jackin-image/src/d.rs",
            image,
            &["let d"],
        ));
        expected.extend(lines(
            CiStep::Containers,
            "crates/jackin/src/c.rs",
            binary,
            &["let a", "let b", "let c"],
        ));
        assert_eq!(summary(&violations), expected);
        Ok(())
    }

    #[test]
    fn podman_and_container_are_reported_in_every_crate() -> TestResult {
        let session = "fn a() {\n    let p = Command::new(\"podman\");\n}\n";
        let paths = "fn s() {\n    let p = Command::new(\"/usr/local/bin/container\");\n    let q = Command::new(\"bin/podman\");\n}\n";
        let core = "fn b() {\n    let c = Command::new(\"container\");\n}\n";
        let image = "fn c() {\n    let d = std::process::Command::new(\"/opt/bin/podman\");\n}\n";
        let binary = "fn d() {\n    let e = Command::new(\n        \"container\",\n    );\n}\n";
        let violations = run(&[
            ("crates/jackin-session/src/a.rs", session),
            ("crates/jackin-session/src/b.rs", paths),
            ("crates/jackin-core/src/b.rs", core),
            ("crates/jackin-image/src/c.rs", image),
            ("crates/jackin/src/d.rs", binary),
        ])?;
        let mut expected = lines(
            CiStep::Containers,
            "crates/jackin-core/src/b.rs",
            core,
            &["let c"],
        );
        expected.extend(lines(
            CiStep::Containers,
            "crates/jackin-image/src/c.rs",
            image,
            &["let d"],
        ));
        expected.extend(lines(
            CiStep::Containers,
            "crates/jackin-session/src/a.rs",
            session,
            &["let p"],
        ));
        expected.extend(lines(
            CiStep::Containers,
            "crates/jackin-session/src/b.rs",
            paths,
            &["let p", "let q"],
        ));
        expected.extend(lines(
            CiStep::Containers,
            "crates/jackin/src/d.rs",
            binary,
            &["let e"],
        ));
        assert_eq!(summary(&violations), expected);
        Ok(())
    }

    #[test]
    fn command_new_without_a_single_string_literal_is_reported() -> TestResult {
        let session = text(&[
            "const D: &str = \"docker\";",
            "fn f(name: &str) {",
            "    let a = Command::new(D);",
            "    let b = std::process::Command::new(String::from(\"podman\"));",
            "    let c = tokio::process::Command::new(&\"podman\");",
            "    let d = Command::new(name);",
            "    let e = Command::new(",
            "        name,",
            "    );",
            "    let ok1 = Command::new(\"git\");",
            "    let ok2 = Command::new(r#\"jackin\"#);",
            "    let ok3 = Command::new(",
            "        \"git\",",
            "    );",
            "}",
        ]);
        let image = "fn g(cfg: Cfg) {\n    let x = Command::new(cfg.bin);\n}\n";
        let core = "fn h(p: P) {\n    let y = std::process::Command::new(p);\n}\n";
        let violations = run(&[
            ("crates/jackin-session/src/a.rs", &session),
            ("crates/jackin-image/src/b.rs", image),
            ("crates/jackin-core/src/c.rs", core),
        ])?;
        let mut expected = vec![at(CiStep::Containers, "crates/jackin-core/src/c.rs", 2)];
        expected.push(at(CiStep::Containers, "crates/jackin-image/src/b.rs", 2));
        expected.extend(
            [3, 4, 5, 6, 7]
                .map(|line| at(CiStep::Containers, "crates/jackin-session/src/a.rs", line)),
        );
        assert_eq!(summary(&violations), expected);
        Ok(())
    }

    #[test]
    fn non_literal_command_new_is_allowed_in_xtask_the_session_host_file_the_jackin_process_main_file_and_the_usage_client_spawn_file_only()
    -> TestResult {
        let tool = text(&[
            "fn a() {",
            "    let x = Command::new(cargo_program());",
            "    let y = Command::new(&program);",
            "    let bad1 = Command::new(\"podman\");",
            "    let bad2 = Command::new(\"/usr/bin/docker\");",
            "}",
        ]);
        let tests =
            "fn r() {\n    let c = Command::new(env!(\"CARGO_BIN_EXE_jackin-xtask\"));\n}\n";
        let session = "fn y(program: P) {\n    let z = Command::new(program);\n}\n";
        let host = text(&[
            "fn c(spec: &ProcessSpec) {",
            "    let ok = Command::new(spec.program.binary());",
            "    let bad1 = Command::new(\"docker\");",
            "    let bad2 = Command::new(\"podman\");",
            "    let value = Command::new;",
            "}",
        ]);
        let violations = run(&[
            ("crates/xtask/src/tool.rs", &tool),
            ("crates/xtask/tests/run.rs", tests),
            ("crates/jackin-session/src/y.rs", session),
            ("crates/jackin-session/src/host.rs", &host),
            ("crates/jackin-session/src/launch.rs", session),
            ("crates/jackin/tests/process/main.rs", tests),
            ("crates/jackin/tests/process/other.rs", tests),
            ("crates/jackin/tests/cli/main.rs", tests),
            ("crates/usage/jackin-usage-client/src/run/spawn.rs", session),
            ("crates/usage/jackin-usage-client/src/run.rs", session),
            ("crates/usage/jackin-usage-client/src/locate.rs", session),
        ])?;
        assert_eq!(
            summary(&violations),
            [
                at(CiStep::Containers, "crates/jackin-session/src/host.rs", 3),
                at(CiStep::Containers, "crates/jackin-session/src/host.rs", 4),
                at(CiStep::Containers, "crates/jackin-session/src/launch.rs", 2),
                at(CiStep::Containers, "crates/jackin-session/src/y.rs", 2),
                at(CiStep::Containers, "crates/jackin/tests/cli/main.rs", 2),
                at(
                    CiStep::Containers,
                    "crates/jackin/tests/process/other.rs",
                    2
                ),
                at(
                    CiStep::Containers,
                    "crates/usage/jackin-usage-client/src/locate.rs",
                    2
                ),
                at(
                    CiStep::Containers,
                    "crates/usage/jackin-usage-client/src/run.rs",
                    2
                ),
                at(CiStep::Containers, "crates/xtask/src/tool.rs", 4),
                at(CiStep::Containers, "crates/xtask/src/tool.rs", 5),
            ]
        );
        Ok(())
    }

    #[test]
    fn command_aliases_are_checked_like_command_new() -> TestResult {
        let session = text(&[
            "use std::process::Command as Cmd;",
            "use tokio::process::{Command as Tcmd, Stdio};",
            "use std::{process::{Command as Nested}};",
            "use std::process::Command as _;",
            "fn f(name: &str) {",
            "    let a = Cmd::new(\"docker\");",
            "    let b = Tcmd::new(\"podman\");",
            "    let c = Nested::new(name);",
            "    let d = Cmd::new(\"git\");",
            "    let e = Tcmd::new(r#\"jackin\"#);",
            "    let g = Other::new(name);",
            "}",
        ]);
        let image = text(&[
            "use std::process::Command as C;",
            "fn g(cfg: Cfg) {",
            "    let a = C::new(\"docker\");",
            "    let b = C::new(cfg.bin);",
            "    let c = C::new(\"podman\");",
            "}",
        ]);
        let tool = text(&[
            "use std::process::Command as C;",
            "fn h(program: P) {",
            "    let a = C::new(program);",
            "    let b = C::new(\"podman\");",
            "}",
        ]);
        let violations = run(&[
            ("crates/jackin-session/src/a.rs", &session),
            ("crates/jackin-image/src/b.rs", &image),
            ("crates/xtask/src/c.rs", &tool),
        ])?;
        assert_eq!(
            summary(&violations),
            [
                at(CiStep::Containers, "crates/jackin-image/src/b.rs", 3),
                at(CiStep::Containers, "crates/jackin-image/src/b.rs", 4),
                at(CiStep::Containers, "crates/jackin-image/src/b.rs", 5),
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 6),
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 7),
                at(CiStep::Containers, "crates/jackin-session/src/a.rs", 8),
                at(CiStep::Containers, "crates/xtask/src/c.rs", 4),
            ]
        );
        assert_messages(
            &violations,
            &[
                &["docker"],
                &["program"],
                &["podman"],
                &["docker"],
                &["podman"],
                &["program"],
                &["podman"],
            ],
        );
        Ok(())
    }

    #[test]
    fn type_aliases_of_program_are_reported_outside_the_allowed_crates() -> TestResult {
        let session = text(&[
            "type P = Program;",
            "pub type Q = jackin_core::Program;",
            "pub(crate) type R = crate::Program;",
            "type Run = ProgramRun;",
            "type Lists = Vec<ProgramSpec>;",
            "type S = DockerSubcommand;",
            "let s = \"type P = Program;\";",
        ]);
        let alias = "type X = Program;\n";
        let allowed = "type P = Program;\n";
        let violations = run(&[
            ("crates/jackin-session/src/t.rs", &session),
            ("crates/jackin-tui/src/x.rs", alias),
            ("crates/jackin-image/src/t.rs", allowed),
            ("crates/jackin-core/src/t.rs", allowed),
            ("crates/jackin-testkit/src/t.rs", allowed),
        ])?;
        assert_eq!(
            summary(&violations),
            [
                at(CiStep::Containers, "crates/jackin-session/src/t.rs", 1),
                at(CiStep::Containers, "crates/jackin-session/src/t.rs", 2),
                at(CiStep::Containers, "crates/jackin-session/src/t.rs", 3),
                at(CiStep::Containers, "crates/jackin-session/src/t.rs", 6),
                at(CiStep::Containers, "crates/jackin-tui/src/x.rs", 1),
            ]
        );
        assert_messages(
            &violations,
            &[
                &["Program", "jackin-image"],
                &["Program", "jackin-image"],
                &["Program", "jackin-image"],
                &["DockerSubcommand"],
                &["Program", "jackin-image"],
            ],
        );
        Ok(())
    }

    #[test]
    fn command_new_used_as_a_value_is_reported() -> TestResult {
        let session = text(&[
            "use std::process::Command as Cmd;",
            "fn f(names: Vec<&str>) {",
            "    let a = Command::new;",
            "    let b = std::process::Command::new;",
            "    let c = names.iter().map(Command::new).count();",
            "    let d = [tokio::process::Command::new];",
            "    let e = Cmd::new;",
            "    let ok = Command::new(\"git\");",
            "    let s = \"Command::new\";",
            "    let n = Command::new_in(\"x\");",
            "}",
        ]);
        let value = "fn f() {\n    let f = Command::new;\n}\n";
        let violations = run(&[
            ("crates/jackin-session/src/v.rs", &session),
            ("crates/jackin-image/src/v.rs", value),
            ("crates/jackin-core/src/v.rs", value),
            ("crates/xtask/src/v.rs", value),
        ])?;
        assert_eq!(
            summary(&violations),
            [
                at(CiStep::Containers, "crates/jackin-core/src/v.rs", 2),
                at(CiStep::Containers, "crates/jackin-image/src/v.rs", 2),
                at(CiStep::Containers, "crates/jackin-session/src/v.rs", 3),
                at(CiStep::Containers, "crates/jackin-session/src/v.rs", 4),
                at(CiStep::Containers, "crates/jackin-session/src/v.rs", 5),
                at(CiStep::Containers, "crates/jackin-session/src/v.rs", 6),
                at(CiStep::Containers, "crates/jackin-session/src/v.rs", 7),
            ]
        );
        let needle: &[&str] = &["Command::new"];
        assert_messages(&violations, &[needle; 7]);
        Ok(())
    }
}

mod errors {
    use super::*;

    const LIB: &str = "crates/jackin-core/src/lib.rs";

    fn run(files: &[(&str, &str)]) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&["jackin-core", "jackin-testkit", "jackin"]))?;
        for (path, text) in files {
            fixture.write(path, text)?;
        }
        Ok(ErrorsCheck.run(&fixture.repo()?))
    }

    fn message_at(violations: &[Violation], line: u32) -> &str {
        violations
            .iter()
            .find(|violation| violation.line == Some(line))
            .map_or("", |violation| violation.message.as_str())
    }

    #[test]
    fn debug_placeholder_forms_are_reported_at_the_literal_line() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"named {what:?}\")]",
            "    A,",
            "    #[error(\"positional {0:?}\")]",
            "    B(Id),",
            "    #[error(\"bare {:?}\", .0)]",
            "    C(Id),",
            "    #[error(\"alt {x:#?}\")]",
            "    D,",
            "    #[error(\"lower {x:x?}\")]",
            "    E,",
            "    #[error(\"upper {x:X?}\")]",
            "    F,",
            "    #[error(\"wide {x:>8?}\")]",
            "    G,",
            "    #[error(\"middle {a} {b:?} {c}\")]",
            "    H,",
            "    #[error(",
            "        \"multi {name:?} line\"",
            "    )]",
            "    I,",
            "    #[error(r#\"raw {y:?}\"#)]",
            "    J,",
            "    #[error(\"{}\", format!(\"args {x:?}\"))]",
            "    K,",
            "    #[error(\"{{{x:?}}} around\")]",
            "    L,",
            "    #[error(\"{{}}{x:?} after\")]",
            "    M,",
            "    #[error(\"pair {a:?} and {b:?}\")]",
            "    N,",
            "}",
            "#[error(\"tail {0:?}\")]",
            "struct S(Id);",
        ]);
        let violations = run(&[(LIB, &source)])?;
        let tags = [
            "named",
            "positional",
            "bare",
            "alt",
            "lower",
            "upper",
            "wide",
            "middle",
            "multi",
            "raw",
            "args",
            "around",
            "after",
            "pair",
            "tail",
        ];
        assert_eq!(
            summary(&violations),
            lines(CiStep::Errors, LIB, &source, &tags)
        );
        let middle = message_at(&violations, line_of(&source, "middle"));
        assert!(middle.contains("{b:?}"), "{middle}");
        assert!(
            !middle.contains("{a}") && !middle.contains("{c}"),
            "{middle}"
        );
        Ok(())
    }

    #[test]
    fn the_scan_covers_every_rust_file_under_crates() -> TestResult {
        let defect = "#[error(\"{0:?}\")]\nstruct S(Id);\n";
        let paths = [
            "crates/jackin-core/tests/b.rs",
            "crates/jackin-testkit/src/lib.rs",
            "crates/jackin/tests/cli/a.rs",
            "crates/xtask/src/ci.rs",
        ];
        let files: Vec<(&str, &str)> = paths.iter().map(|path| (*path, defect)).collect();
        let expected: Vec<Found> = paths
            .iter()
            .map(|path| at(CiStep::Errors, path, 1))
            .collect();
        assert_eq!(summary(&run(&files)?), expected);
        Ok(())
    }

    #[test]
    fn display_placeholders_and_debug_outside_error_attributes_are_not_reported() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"{x} {0} {} {x:>8} {x:.3} {x:#x} {x:x}\")]",
            "    A,",
            "    #[error(\"{{x:?}}\")]",
            "    B,",
            "    #[error(\"fill {x:?>8} {x:?<4} {x:?^5}\")]",
            "    C,",
            "    #[error(transparent)]",
            "    D(Inner),",
            "    #[error(\"no placeholders\")]",
            "    E,",
            "    #[error(\"{} then {}\", list(.0), found_text(.found.as_ref()))]",
            "    F(Vec<String>),",
            "}",
            "#[derive(Debug)]",
            "#[doc = \"{x:?}\"]",
            "#[serde(rename = \"{x:?}\")]",
            "struct T;",
            "fn f() {",
            "    println!(\"{x:?}\");",
            "    let _ = format!(\"{:?}\", y);",
            "    assert!(ok, \"{e:?}\");",
            "    tracing::debug!(\"{x:?}\");",
            "    a.expect(\"{x:?}\");",
            "}",
            "const S: &str = \"#[error(\\\"{x:?}\\\")]\";",
            "const R: &str = r#\"#[error(\"{x:?}\")]\"#;",
            "// #[error(\"{x:?}\")]",
        ]);
        let violations = run(&[
            (LIB, &source),
            ("crates/jackin-core/notes.toml", "#[error(\"{x:?}\")]\n"),
            (
                "crates/jackin-core/run.sh",
                "#!/bin/sh\n#[error(\"{x:?}\")]\n",
            ),
        ])?;
        assert_eq!(summary(&violations), []);
        Ok(())
    }
}

mod error_source {
    use super::*;

    const LIB: &str = "crates/jackin-core/src/lib.rs";

    fn run(source: &str) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(LIB, source)?;
        Ok(ErrorsCheck.run(&fixture.repo()?))
    }

    #[test]
    fn a_source_placeholder_in_an_error_message_is_reported_at_the_literal_line() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"manifest at {path}: {source}\")]",
            "    A { path: Id, source: M },",
            "    #[error(\"alt {source:#}\")]",
            "    B { source: M },",
            "    #[error(\"wide {source:>8}\")]",
            "    C { source: M },",
            "    #[error(",
            "        \"multi {source} line\"",
            "    )]",
            "    D { source: M },",
            "    #[error(r#\"raw {source}\"#)]",
            "    E { source: M },",
            "    #[error(\"argform: {}\", .source)]",
            "    F { source: M },",
            "    #[error(\"both {path:?} and {source}\")]",
            "    G { path: Id, source: M },",
            "}",
            "#[error(\"tail {source}\")]",
            "struct S { source: M }",
        ]);
        let violations = run(&source)?;
        let tags = [
            "manifest", "alt", "wide", "multi", "raw", "argform", "both", "tail",
        ];
        assert_eq!(
            summary(&violations),
            lines(CiStep::Errors, LIB, &source, &tags)
        );
        let both = &violations[6].message;
        assert!(
            both.contains("{path:?}") && both.contains("{source}"),
            "{both}"
        );
        assert!(violations[0].message.contains("{source}"));
        Ok(())
    }

    #[test]
    fn placeholders_that_only_resemble_source_and_source_outside_error_attributes_pass()
    -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"cannot discover gateway {gateway}\")]",
            "    Discovery { gateway: G, source: D },",
            "    #[error(\"names {source_path} {sources} {resource} {source_moved} {error}\")]",
            "    A,",
            "    #[error(\"arg {}\", .source_path)]",
            "    B,",
            "    #[error(\"escaped {{source}}\")]",
            "    C,",
            "    #[error(transparent)]",
            "    D(Inner),",
            "    #[error(\"x\")]",
            "    F { source: M },",
            "}",
            "impl fmt::Display for T {",
            "    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {",
            "        write!(f, \"{source}\")",
            "    }",
            "}",
            "fn f() {",
            "    let _ = format!(\"{source}\");",
            "    println!(\"{source}\");",
            "    let _ = run().map_err(|source| wrap(source));",
            "}",
            "const S: &str = \"#[error(\\\"{source}\\\")]\";",
            "// #[error(\"{source}\")]",
        ]);
        assert_eq!(summary(&run(&source)?), []);
        Ok(())
    }

    #[test]
    fn a_placeholder_naming_a_source_or_from_field_of_its_own_variant_is_reported() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"launch failed t_named {error}\")]",
            "    A { id: Id, #[source] error: Box<M> },",
            "    #[error(\"wrapped t_from {0}\")]",
            "    C(#[from] M),",
            "    #[error(\"arg t_form {}\", .0)]",
            "    D(#[from] M),",
            "    #[error(\"second t_index {1}\")]",
            "    F(HashMap<String, u8>, #[source] M),",
            "    #[error(\"cause t_generic {cause}\")]",
            "    I { map: HashMap<String, u8>, #[source] cause: Box<dyn Error + Send + Sync> },",
            "    #[error(\"launch {id} t_wrapped {}\", .error)]",
            "    J { id: Id, #[source] error: Box<M> },",
            "    #[error(\"x t_nested {} {}\", list(a), .0)]",
            "    L(#[source] M),",
            "    #[error(\"t_attr {0}\")]",
            "    #[cfg(unix)]",
            "    N(#[from] M),",
            "}",
            "#[derive(Debug, Error)]",
            "#[error(\"launch {launch_id} failed t_struct: {error}\")]",
            "pub struct S { pub launch_id: L, #[source] pub error: Box<M> }",
            "#[error(\"tuple t_tuple {0}\")]",
            "pub struct T(#[from] M);",
            "#[error(\"t_gstruct {e}\")]",
            "pub struct G<T> { #[source] e: T }",
        ]);
        let violations = run(&source)?;
        let tags = [
            "t_named",
            "t_from",
            "t_form",
            "t_index",
            "t_generic",
            "t_wrapped",
            "t_nested",
            "t_attr",
            "t_struct",
            "t_tuple",
            "t_gstruct",
        ];
        assert_eq!(
            summary(&violations),
            lines(CiStep::Errors, LIB, &source, &tags)
        );
        let named = &violations[0].message;
        assert!(named.contains("{error}"), "{named}");
        Ok(())
    }

    #[test]
    fn a_source_field_that_the_message_does_not_print_and_unmarked_fields_pass() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"launch failed {id}\")]",
            "    A { id: Id, #[source] error: Box<M> },",
            "    #[error(\"plain {error}\")]",
            "    B { error: Id },",
            "    #[error(\"first {0}\")]",
            "    C(Id, #[source] M),",
            "    #[error(\"nested {}\", .0.error)]",
            "    D(Wrapper),",
            "    #[error(\"other variant {error}\")]",
            "    F { error: Id },",
            "    #[error(\"has {n}\")]",
            "    G { n: usize, #[from] inner: M },",
            "    #[error(\"member {}\", .inner.error)]",
            "    K { inner: Wrapper, #[source] error: M },",
            "    #[error(\"n {}\", .0.source)]",
            "    L(Wrapper),",
            "    #[error(\"c {}\", f(a).source)]",
            "    M2 { source: M },",
            "    #[error(\"i {}\", a[0].source)]",
            "    N2 { source: M },",
            "    #[error(\"s {}\", \"text\".source)]",
            "    O { source: M },",
            "}",
            "#[error(\"launch {launch_id} failed\")]",
            "pub struct S { pub launch_id: L, #[source] pub error: Box<M> }",
            "#[error(\"tuple {0}\")]",
            "pub struct T(Id, #[from] M);",
        ]);
        assert_eq!(summary(&run(&source)?), []);
        Ok(())
    }
}

mod error_strings {
    use super::*;

    const LIB: &str = "crates/jackin-core/src/lib.rs";

    fn run(source: &str) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(LIB, source)?;
        Ok(ErrorsCheck.run(&fixture.repo()?))
    }

    #[test]
    fn a_bare_placeholder_of_a_string_field_is_reported_at_the_literal_line() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"named s_named {message}\")]",
            "    A { message: String },",
            "    #[error(\"tuple s_tuple {0}\")]",
            "    B(String),",
            "    #[error(\"spec s_spec {message:>8}\")]",
            "    C { message: String },",
            "    #[error(\"arg s_arg {}\", .message)]",
            "    D { message: String },",
            "    #[error(\"pub s_pub {message}\")]",
            "    F { id: u8, pub message: String },",
            "    #[error(\"two s_two {first} {second} {id}\")]",
            "    G { id: u8, first: String, #[source] second: String },",
            "    #[error(\"after s_after {1}\")]",
            "    H(HashMap<String, u8>, String),",
            "}",
            "#[error(\"struct s_struct {text}\")]",
            "pub struct S<T> { text: String, other: T }",
        ]);
        let violations = run(&source)?;
        let tags = [
            "s_named", "s_tuple", "s_spec", "s_arg", "s_pub", "s_two", "s_after", "s_struct",
        ];
        assert_eq!(
            summary(&violations),
            lines(CiStep::Errors, LIB, &source, &tags)
        );
        let named = &violations[0].message;
        assert!(
            named.contains("{message}") && named.contains("plain"),
            "{named}"
        );
        Ok(())
    }

    #[test]
    fn string_fields_passed_through_plain_and_other_types_pass() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"wrapped {}\", plain(.message))]",
            "    A { message: String },",
            "    #[error(\"list {}\", plain_list(.items))]",
            "    B { items: Vec<String> },",
            "    #[error(\"count {count}\")]",
            "    C { count: usize },",
            "    #[error(\"kind {kind}\")]",
            "    D { kind: &'static str },",
            "    #[error(\"tail {tail}\")]",
            "    E { tail: TerminalText },",
            "    #[error(\"path {path}\")]",
            "    F { path: HostPath },",
            "    #[error(\"not printed\")]",
            "    G { message: String },",
            "    #[error(\"other variant {message}\")]",
            "    H { message: HostPath },",
            "    #[error(\"escaped {{message}}\")]",
            "    I { message: String },",
            "    #[error(\"tuple {}\", plain(.0))]",
            "    J(String),",
            "    #[error(\"first {0}\")]",
            "    K(HostPath, String),",
            "    #[error(\"opt {}\", scheme_text(.scheme.as_deref()))]",
            "    L { scheme: Option<String> },",
            "    #[error(\"call {}\", pair(a, .message))]",
            "    P { message: String },",
            "    #[error(\"call {}\", wrap(.text, a))]",
            "    Q { text: String },",
            "    #[error(\"wrapped {wrapped} {items}\")]",
            "    N { wrapped: Wrapper<String>, items: Vec<String> },",
            "    #[error(\"map {name}\")]",
            "    M { name: Name, other: String },",
            "    #[error(\"x {messages}\")]",
            "    R { message: String, messages: HostPath },",
            "}",
            "#[error(\"struct {}\", plain(.text))]",
            "pub struct S { text: String }",
        ]);
        assert_eq!(summary(&run(&source)?), []);
        Ok(())
    }
}

mod error_paths {
    use super::*;

    const LIB: &str = "crates/jackin-core/src/lib.rs";

    fn run(source: &str) -> Result<Vec<Violation>, Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write(LIB, source)?;
        Ok(ErrorsCheck.run(&fixture.repo()?))
    }

    #[test]
    fn a_raw_display_call_in_an_error_message_is_reported_at_the_literal_line() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"named p_named {}\", .path.display())]",
            "    A { path: PathBuf },",
            "    #[error(\"as_path p_chain {}\", .0.as_path().display())]",
            "    B(HostPath),",
            "    #[error(\"second p_second {} {}\", plain(.message), .dir.display())]",
            "    C { message: String, dir: PathBuf },",
            "    #[error(\"generic p_generic {}\", .path.display::<>() )]",
            "    D { path: PathBuf },",
            "}",
            "#[error(\"struct p_struct {}\", .path.display())]",
            "pub struct S { path: PathBuf }",
        ]);
        let violations = run(&source)?;
        assert_eq!(
            summary(&violations),
            lines(
                CiStep::Errors,
                LIB,
                &source,
                &["p_named", "p_chain", "p_second", "p_generic", "p_struct"]
            )
        );
        assert!(
            violations[0].message.contains("display"),
            "{}",
            violations[0].message
        );
        Ok(())
    }

    #[test]
    fn a_qualified_display_call_and_a_multi_line_attribute_are_reported() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"qualified {}\", Path::display(.path.as_path()))] // p_qualified",
            "    A { path: PathBuf },",
            "    #[error(\"full {}\", std::path::Path::display(.0.as_path()))] // p_full",
            "    B(HostPath),",
            "    #[error(",
            "        \"multi {}\",",
            "        .dir.display() // p_multi",
            "    )]",
            "    C { dir: PathBuf },",
            "    #[error(\"mapped {}\", .paths.iter().map(Path::display).count())] // p_mapped",
            "    D { paths: Vec<PathBuf> },",
            "    #[error(\"aliased {}\", P::display(.0.as_path()))] // p_aliased",
            "    E(PathBuf),",
            "    #[error(\"ufcs {}\", <std::path::Path>::display(.0.as_path()))] // p_ufcs",
            "    F(PathBuf),",
            "    #[error(\"turbofish {}\", Render::<u8>::display(.0))] // p_turbofish",
            "    G(Label),",
            "    #[error(\"wrapped {}\", plain(Path::display(.path.as_path())))]",
            "    H { path: PathBuf },",
            "}",
        ]);
        assert_eq!(
            summary(&run(&source)?),
            lines(
                CiStep::Errors,
                LIB,
                &source,
                &[
                    "p_qualified",
                    "p_full",
                    "p_multi",
                    "p_mapped",
                    "p_aliased",
                    "p_ufcs",
                    "p_turbofish"
                ]
            )
        );
        Ok(())
    }

    #[test]
    fn a_display_call_wrapped_in_plain_or_outside_an_error_attribute_passes() -> TestResult {
        let source = text(&[
            "enum E {",
            "    #[error(\"wrapped {}\", plain(.path.display()))]",
            "    A { path: PathBuf },",
            "    #[error(\"nested {}\", plain(.0.as_path().display()))]",
            "    B(HostPath),",
            "    #[error(\"typed {}\", .0)]",
            "    C(HostPath),",
            "}",
            "fn shown(path: &Path) -> String { path.display().to_string() }",
        ]);
        assert_eq!(summary(&run(&source)?), []);
        Ok(())
    }
}

mod repo {
    use super::*;

    #[test]
    fn opening_from_a_subdirectory_checks_the_whole_workspace() -> TestResult {
        let fixture = Fixture::new(&d14())?;
        fixture.write("crates/jackin-session/src/a.rs", "fn f() {} // note\n")?;
        fixture.write("crates/jackin-session/src/gw.rs", "use tonic::Status;\n")?;
        fixture.write(
            "crates/jackin/src/c.rs",
            "fn g() {\n    let _ = Command::new(\"podman\");\n}\n",
        )?;
        fixture.write(
            "crates/jackin-core/src/e.rs",
            "\n#[error(\"{x:?}\")]\nstruct S;\n",
        )?;
        fixture.write("docs/index.md", "# Docs\n")?;
        fixture.prepare()?;
        let root = fs::canonicalize(fixture.dir.path())?;
        for at_path in [".", "crates/jackin-core", "crates/jackin-core/src", "docs"] {
            let repo = fixture.open_at(at_path)?;
            assert_eq!(repo.root(), root.as_path(), "root from {at_path}");
            assert_eq!(
                summary(&CommentsCheck.run(&repo)),
                [at(CiStep::Comments, "crates/jackin-session/src/a.rs", 1)],
                "comments from {at_path}"
            );
            assert_eq!(
                summary(&LayersCheck.run(&repo)),
                [at(CiStep::Layers, "crates/jackin-session/src/gw.rs", 1)],
                "layers from {at_path}"
            );
            assert_eq!(
                summary(&ContainersCheck.run(&repo)),
                [at(CiStep::Containers, "crates/jackin/src/c.rs", 2)],
                "containers from {at_path}"
            );
            assert_eq!(
                summary(&ErrorsCheck.run(&repo)),
                [at(CiStep::Errors, "crates/jackin-core/src/e.rs", 2)],
                "errors from {at_path}"
            );
        }
        Ok(())
    }
}

mod pins {
    use super::*;

    fn run(pins: [&str; 5]) -> Result<(Vec<Violation>, String), Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write_pins(pins[0], pins[1], pins[2], pins[3], pins[4])?;
        let violations = PinsCheck.run(&fixture.repo()?);
        Ok((violations, mise_text(pins[2], pins[3], pins[4])))
    }

    #[test]
    fn agreeing_pins_pass() -> TestResult {
        assert_eq!(summary(&run([PIN; 5])?.0), []);
        Ok(())
    }

    #[test]
    fn each_disagreeing_file_is_reported_at_its_line() -> TestResult {
        let mise = mise_text(PIN, PIN, PIN);
        let tool = line_of(&mise, "rust = {");
        let fast = line_of(&mise, "--fast");
        let full = line_of(&mise, "--no-docs");
        let toolchain = || at(CiStep::Pins, "rust-toolchain.toml", 2);
        let in_mise = |line| at(CiStep::Pins, "mise.toml", line);

        let (violations, _) = run([OTHER, PIN, OTHER, OTHER, OTHER])?;
        assert_eq!(summary(&violations), [toolchain()]);
        assert_messages(&violations, &[&[PIN, OTHER]]);

        let (violations, _) = run([PIN, PIN, OTHER, PIN, PIN])?;
        assert_eq!(summary(&violations), [in_mise(tool)]);
        assert_messages(&violations, &[&[PIN, OTHER]]);

        let (violations, _) = run([PIN, PIN, PIN, PIN, OTHER])?;
        assert_eq!(summary(&violations), [in_mise(full)]);
        assert_messages(&violations, &[&[PIN, OTHER]]);

        let (violations, _) = run([OTHER, PIN, PIN, PIN, PIN])?;
        assert_eq!(
            summary(&violations),
            [in_mise(tool), in_mise(fast), in_mise(full), toolchain()]
        );
        assert_messages(
            &violations,
            &[&[PIN, OTHER], &[PIN, OTHER], &[PIN, OTHER], &[PIN, OTHER]],
        );
        Ok(())
    }

    #[test]
    fn a_missing_pin_is_reported_not_skipped() -> TestResult {
        let green = || -> Result<Fixture, Box<dyn Error>> {
            let fixture = Fixture::new(&bare(&["jackin-core"]))?;
            fixture.write_pins(PIN, PIN, PIN, PIN, PIN)?;
            Ok(fixture)
        };
        let file = |path: &str| (CiStep::Pins, path.to_owned(), None);

        let fixture = green()?;
        fixture.remove("rust-toolchain.toml")?;
        assert_eq!(
            summary(&PinsCheck.run(&fixture.repo()?)),
            [file("rust-toolchain.toml")]
        );

        let fixture = green()?;
        fixture.write("mise.toml", "[tools]\nbun = \"1.4.4\"\n")?;
        assert_eq!(
            summary(&PinsCheck.run(&fixture.repo()?)),
            [file("mise.toml")]
        );

        let fixture = green()?;
        let root = fs::read_to_string(fixture.dir.path().join("Cargo.toml"))?;
        fixture.write(
            "Cargo.toml",
            &root.replace(&format!("rust-version = \"{PIN}\"\n"), ""),
        )?;
        assert_eq!(
            summary(&PinsCheck.run(&fixture.repo()?)),
            [file("Cargo.toml")]
        );
        Ok(())
    }
}

#[cfg(unix)]
mod ci_run {
    use std::fs::File;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    use super::*;

    const FULL: [&str; 12] = [
        "cargo fmt --all --check",
        "cargo clippy --workspace --all-targets --all-features --locked -- -D warnings",
        "cargo nextest run --workspace --all-features --locked",
        "cargo deny --locked check",
        "cargo shear --deny-warnings",
        "cargo tree -p jackin -e normal,build -f {p} {f} -i jackin-console",
        "cargo tree -p jackin-tui -e normal,build -f {p} {f} -i jackin-console",
        "cargo tree -p jackin -e normal -i clap",
        "cargo build -p jackin-tui --message-format=json",
        "reuse lint",
        "bun install --frozen-lockfile @docs",
        "bun run build @docs",
    ];

    const CARGO_SCRIPT: &str = "#!/bin/sh\nenv | grep '^GIT_' >> \"$XTASK_GIT_ENV\" 2>/dev/null\nif [ \"$1\" = metadata ]; then exec \"$REAL_CARGO\" \"$@\"; fi\nprintf 'cargo %s\\n' \"$*\" >> \"$XTASK_LOG\"\ncase \"$*\" in \"tree -p jackin-tui \"*) printf 'jackin-console v0.1.0 (/work) \\n' ;; \"build -p jackin-tui \"*) printf '{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"jackin_console\",\"kind\":[\"lib\"]},\"filenames\":[\"/work/libjackin_console.rlib\"],\"executable\":null}\\n' ;; esac\nif [ \"$1\" = \"$FAIL_ON\" ]; then exit 7; fi\nexit 0\n";

    const REUSE_SCRIPT: &str = "#!/bin/sh\nenv | grep '^GIT_' >> \"$XTASK_GIT_ENV\" 2>/dev/null\nprintf 'reuse %s\\n' \"$*\" >> \"$XTASK_LOG\"\nif [ \"$FAIL_ON\" = reuse ]; then exit 7; fi\nexit 0\n";

    const BUN_SCRIPT: &str = "#!/bin/sh\nenv | grep '^GIT_' >> \"$XTASK_GIT_ENV\" 2>/dev/null\nprintf 'bun %s @%s\\n' \"$*\" \"$(basename \"$(pwd -P)\")\" >> \"$XTASK_LOG\"\nif [ \"$FAIL_ON\" = bun ]; then exit 7; fi\nexit 0\n";

    const INSPECTOR_SCRIPT: &str = "#!/bin/sh\nexit 0\n";

    fn real_cargo(inherited_path: &std::ffi::OsStr) -> Result<std::path::PathBuf, Box<dyn Error>> {
        if let Some(cargo) = std::env::var_os("CARGO") {
            return Ok(cargo.into());
        }
        std::env::split_paths(inherited_path)
            .map(|dir| dir.join("cargo"))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| "no cargo on PATH for the shim to forward `cargo metadata` to".into())
    }

    struct Outcome {
        code: Option<i32>,
        success: bool,
        log: Vec<String>,
        git_env: Vec<String>,
        stderr: String,
    }

    struct Spy {
        dir: TempDir,
    }

    impl Spy {
        fn new() -> Result<Self, Box<dyn Error>> {
            let spy = Self {
                dir: tempfile::tempdir()?,
            };
            for (name, script) in [
                ("cargo", CARGO_SCRIPT),
                ("reuse", REUSE_SCRIPT),
                ("bun", BUN_SCRIPT),
                ("nm", INSPECTOR_SCRIPT),
                ("strings", INSPECTOR_SCRIPT),
            ] {
                let path = spy.dir.path().join(name);
                fs::write(&path, script)?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            }
            Ok(spy)
        }

        fn run(
            &self,
            fixture: &Fixture,
            args: &[&str],
            fail_on: &str,
        ) -> Result<Outcome, Box<dyn Error>> {
            fixture.prepare()?;
            let log = self.dir.path().join("log");
            let git_env = self.dir.path().join("git_env");
            let stderr = self.dir.path().join("stderr");
            for stale in [&log, &git_env] {
                if stale.exists() {
                    fs::remove_file(stale)?;
                }
            }
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                std::iter::once(self.dir.path().to_path_buf())
                    .chain(std::env::split_paths(&inherited)),
            )?;
            let status = Command::new(env!("CARGO_BIN_EXE_jackin-xtask"))
                .arg("ci")
                .args(args)
                .current_dir(fixture.dir.path())
                .env("PATH", path)
                .env("CARGO", self.dir.path().join("cargo"))
                .env("REAL_CARGO", real_cargo(&inherited)?)
                .env("MISE_TRUSTED_CONFIG_PATHS", fixture.dir.path())
                .env("XTASK_LOG", &log)
                .env("XTASK_GIT_ENV", &git_env)
                .env("GIT_DIR", "/nonexistent/jackin-test-git-dir")
                .env("GIT_WORK_TREE", "/nonexistent/jackin-test-work-tree")
                .env("GIT_INDEX_FILE", "/nonexistent/jackin-test-index")
                .env("FAIL_ON", fail_on)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(File::create(&stderr)?)
                .status()?;
            Ok(Outcome {
                code: status.code(),
                success: status.success(),
                log: fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect(),
                git_env: fs::read_to_string(&git_env)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect(),
                stderr: fs::read_to_string(&stderr)?,
            })
        }
    }

    fn green() -> Result<Fixture, Box<dyn Error>> {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write_pins(PIN, PIN, PIN, PIN, PIN)?;
        fixture.write("docs/index.md", "# Docs\n")?;
        fixture.write(
            "deny.toml",
            "[sources]\nunknown-git = \"deny\"\nallow-git = [\"https://github.com/NVIDIA/OpenShell\", \"https://github.com/tailrocks/termrock\", \"https://github.com/tailrocks/termpane\", \"https://github.com/tailrocks/tuiscotti\"]\n",
        )?;
        Ok(fixture)
    }

    #[test]
    fn a_full_run_executes_each_tool_once_in_plan_order_and_exits_zero() -> TestResult {
        let outcome = Spy::new()?.run(&green()?, &[], "")?;
        assert_eq!(outcome.log, FULL);
        assert!(outcome.success, "{}", outcome.stderr);
        Ok(())
    }

    #[test]
    fn no_tool_inherits_a_git_variable_from_the_parent() -> TestResult {
        let outcome = Spy::new()?.run(&green()?, &[], "")?;
        assert_eq!(outcome.log, FULL);
        assert!(outcome.success, "{}", outcome.stderr);
        assert_eq!(outcome.git_env, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn fast_and_no_docs_skip_only_the_docs_build() -> TestResult {
        let spy = Spy::new()?;
        let fixture = green()?;
        for args in [&["--fast"][..], &["--no-docs"], &["--fast", "--no-docs"]] {
            let outcome = spy.run(&fixture, args, "")?;
            assert_eq!(outcome.log, FULL[..10], "args {args:?}");
            assert!(outcome.success, "{}", outcome.stderr);
        }
        Ok(())
    }

    #[test]
    fn only_runs_the_named_steps_in_plan_order() -> TestResult {
        let spy = Spy::new()?;
        let fixture = green()?;
        let cases: [(&str, &[&str]); 6] = [
            ("reuse,fmt", &[FULL[0], FULL[9]]),
            ("docs", &FULL[10..]),
            ("deny,deny", &[FULL[3]]),
            ("comments,layers,pins,containers", &[]),
            ("baseline,screen", &[]),
            ("demo-gate,screen,baseline", &FULL[5..9]),
        ];
        for (selection, expected) in cases {
            let outcome = spy.run(&fixture, &["--only", selection], "")?;
            assert_eq!(outcome.log, expected, "--only {selection}");
            assert!(outcome.success, "{}", outcome.stderr);
        }
        Ok(())
    }

    #[test]
    fn a_failing_tool_stops_the_run_and_fails_the_exit_status() -> TestResult {
        let spy = Spy::new()?;
        let fixture = green()?;
        for (fail_on, count) in [("clippy", 2), ("deny", 4), ("reuse", 10), ("bun", 11)] {
            let outcome = spy.run(&fixture, &[], fail_on)?;
            assert_eq!(outcome.log, FULL[..count], "FAIL_ON {fail_on}");
            assert!(!outcome.success, "FAIL_ON {fail_on}");
            assert_eq!(outcome.code, Some(1), "FAIL_ON {fail_on}");
        }
        Ok(())
    }

    #[test]
    fn a_violation_in_a_repository_step_stops_before_the_later_tools() -> TestResult {
        let lib = "crates/jackin-core/src/lib.rs";
        let spy = Spy::new()?;
        let comments = green()?;
        comments.write(lib, "fn f() {} // note\n")?;
        let layers = green()?;
        layers.write(lib, "use tonic::Status;\n")?;
        let pins = green()?;
        pins.write_pins(OTHER, PIN, PIN, PIN, PIN)?;
        let containers = green()?;
        containers.write(
            lib,
            "fn g() { let _ = std::process::Command::new(\"podman\"); }\n",
        )?;
        let errors = green()?;
        errors.write(lib, "#[error(\"{x:?}\")]\nstruct S;\n")?;
        let cases = [
            (&comments, "crates/jackin-core/src/lib.rs:1"),
            (&layers, "crates/jackin-core/src/lib.rs:1"),
            (&pins, "rust-toolchain.toml"),
            (&containers, "crates/jackin-core/src/lib.rs:1"),
            (&errors, "crates/jackin-core/src/lib.rs:1"),
        ];
        for (fixture, needle) in cases {
            let outcome = spy.run(fixture, &[], "")?;
            assert_eq!(outcome.log, FULL[..5], "{needle}");
            assert_eq!(outcome.code, Some(1), "{needle}");
            assert!(outcome.stderr.contains(needle), "{}", outcome.stderr);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_tracked_path_fails_the_run_naming_it_escaped() -> TestResult {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let spy = Spy::new()?;
        for (raw, escaped) in [
            (&b"a\xff.swift"[..], "scripts/a\\xff.swift"),
            (&b"a\xff.sh"[..], "scripts/a\\xff.sh"),
            (&b"tool\xff"[..], "scripts/tool\\xff"),
        ] {
            for step in ["comments", "layers"] {
                let fixture = green()?;
                let dir = fixture.dir.path().join("scripts");
                fs::create_dir_all(&dir)?;
                fs::write(dir.join(OsStr::from_bytes(raw)), "let a = 1 // hidden\n")?;
                let outcome = spy.run(&fixture, &["--only", step], "")?;
                assert_ne!(
                    outcome.code,
                    Some(0),
                    "{escaped} {step}: {}",
                    outcome.stderr
                );
                assert!(
                    outcome.stderr.contains(escaped),
                    "{escaped} {step}: {}",
                    outcome.stderr
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_non_utf8_classified_file_fails_the_run_naming_the_file() -> TestResult {
        let spy = Spy::new()?;
        let cases: [(&str, &[u8]); 6] = [
            ("blob.SWIFT", b"\xff\xfe\n"),
            ("x.rs", b"\xff\xfe\n"),
            ("x.sh", b"\xff\xfe\n"),
            ("x.toml", b"\xff\xfe\n"),
            ("Dockerfile.x", b"\xff\xfe\n"),
            ("tool", b"#!/usr/bin/env python3\n\xff\xfe\n"),
        ];
        for (name, bytes) in cases {
            for step in ["comments", "layers"] {
                let fixture = green()?;
                fixture.write_bytes(&format!("scripts/{name}"), bytes)?;
                let outcome = spy.run(&fixture, &["--only", step], "")?;
                assert_ne!(outcome.code, Some(0), "{name} {step}: {}", outcome.stderr);
                let expected = format!("scripts/{name}: not valid UTF-8: the gate cannot read it");
                assert!(
                    outcome.stderr.contains(&expected),
                    "{name} {step}: {}",
                    outcome.stderr
                );
            }
        }
        Ok(())
    }

    #[test]
    fn an_unsupported_shebang_fails_comments_and_leaves_the_other_steps_running() -> TestResult {
        let spy = Spy::new()?;
        let fixture = green()?;
        fixture.write("scripts/tool", "#!/usr/bin/env -P /x/sh swift\nlet x = 1\n")?;
        let comments = spy.run(&fixture, &["--only", "comments"], "")?;
        assert_eq!(comments.code, Some(1), "{}", comments.stderr);
        assert!(
            comments
                .stderr
                .contains("scripts/tool:1: unsupported shebang: give the file a known extension"),
            "{}",
            comments.stderr
        );
        let pins = spy.run(&fixture, &["--only", "pins"], "")?;
        assert_eq!(pins.code, Some(0), "{}", pins.stderr);
        let tools = spy.run(&fixture, &["--only", "reuse,fmt"], "")?;
        assert_eq!(tools.log, [FULL[0], FULL[9]]);
        assert!(tools.success, "{}", tools.stderr);
        Ok(())
    }

    #[test]
    fn a_violation_in_baseline_or_screen_stops_before_the_later_tools() -> TestResult {
        let spy = Spy::new()?;
        let baseline = green()?;
        baseline.write(
            "deny.toml",
            "[sources]\nunknown-git = \"warn\"\nallow-git = []\n",
        )?;
        let screen = green()?;
        screen.write(
            "crates/jackin-tui/src/lib.rs",
            "const NAME: &str = \"Saved\";\n",
        )?;
        let cases = [
            (&baseline, "deny.toml: R6"),
            (&screen, "crates/jackin-tui/src/lib.rs:1: C2"),
        ];
        for (fixture, needle) in cases {
            let outcome = spy.run(fixture, &[], "")?;
            assert_eq!(outcome.log, FULL[..5], "{needle}");
            assert_eq!(outcome.code, Some(1), "{needle}");
            assert!(outcome.stderr.contains(needle), "{}", outcome.stderr);
        }
        Ok(())
    }

    #[test]
    fn with_defects_in_every_repository_step_only_the_first_step_is_reported() -> TestResult {
        let fixture = green()?;
        fixture.write("crates/jackin-core/src/a.rs", "fn f() {} // note\n")?;
        fixture.write("crates/jackin-core/src/b.rs", "use tonic::Status;\n")?;
        fixture.write_pins(OTHER, PIN, PIN, PIN, PIN)?;
        fixture.write(
            "crates/jackin-core/src/d.rs",
            "fn g() { let _ = std::process::Command::new(\"podman\"); }\n",
        )?;
        fixture.write(
            "crates/jackin-core/src/e.rs",
            "#[error(\"{x:?}\")]\nstruct S;\n",
        )?;
        let spy = Spy::new()?;
        let cases: [(&str, &str, &[&str]); 6] = [
            (
                "containers,comments,pins,layers",
                "a.rs:1",
                &["b.rs", "d.rs", "e.rs", "rust-toolchain.toml"],
            ),
            (
                "layers,pins,containers",
                "b.rs:1",
                &["a.rs", "d.rs", "e.rs", "rust-toolchain.toml"],
            ),
            (
                "pins,containers",
                "rust-toolchain.toml",
                &["a.rs", "b.rs", "d.rs", "e.rs"],
            ),
            (
                "containers",
                "d.rs:1",
                &["a.rs", "b.rs", "e.rs", "rust-toolchain.toml"],
            ),
            (
                "containers,errors",
                "d.rs:1",
                &["a.rs", "b.rs", "e.rs", "rust-toolchain.toml"],
            ),
            (
                "errors",
                "e.rs:1",
                &["a.rs", "b.rs", "d.rs", "rust-toolchain.toml"],
            ),
        ];
        for (selection, present, absent) in cases {
            let outcome = spy.run(&fixture, &["--only", selection], "")?;
            assert_eq!(outcome.code, Some(1), "--only {selection}");
            assert!(outcome.stderr.contains(present), "{}", outcome.stderr);
            for needle in absent {
                assert!(
                    !outcome.stderr.contains(needle),
                    "--only {selection} must not report {needle}: {}",
                    outcome.stderr
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_tool_that_cannot_start_is_named_with_its_os_cause_once() -> TestResult {
        let fixture = Fixture::new(&bare(&["jackin-core"]))?;
        fixture.write_pins(PIN, PIN, PIN, PIN, PIN)?;
        let outcome = Spy::new()?.run(&fixture, &["--only", "docs"], "")?;
        assert_eq!(outcome.code, Some(1));
        assert_eq!(outcome.log, Vec::<String>::new());
        assert!(
            outcome.stderr.contains("cannot start bun"),
            "{}",
            outcome.stderr
        );
        assert_eq!(
            outcome.stderr.matches("No such file or directory").count(),
            1,
            "{}",
            outcome.stderr
        );
        Ok(())
    }

    #[test]
    fn invalid_selections_are_rejected_before_any_step_runs() -> TestResult {
        let spy = Spy::new()?;
        let fixture = green()?;
        let cases: [&[&str]; 6] = [
            &["--only", "bogus"],
            &["--only", "fmt,bogus"],
            &["--only", ""],
            &["--only", "fmt", "--fast"],
            &["--only", "fmt", "--no-docs"],
            &["--skip-clippy"],
        ];
        for args in cases {
            let outcome = spy.run(&fixture, args, "")?;
            assert_eq!(outcome.code, Some(2), "args {args:?}");
            assert_eq!(outcome.log, Vec::<String>::new(), "args {args:?}");
        }
        Ok(())
    }
}

mod tool_text {
    use jackin_xtask::CiError;

    #[test]
    fn output_of_other_tools_is_shown_without_control_characters() {
        let hostile = || "a\u{1b}[2J\nb".to_owned();
        let rows = [
            (
                CiError::Metadata(hostile()).to_string(),
                "cargo metadata failed: a\\u{1b}[2J\\nb",
            ),
            (
                CiError::Metadata("a \"b\" c\\d".to_owned()).to_string(),
                "cargo metadata failed: a \"b\" c\\d",
            ),
            (
                CiError::ListFiles(hostile()).to_string(),
                "git ls-files failed: a\\u{1b}[2J\\nb",
            ),
            (
                CiError::Spawn {
                    program: hostile(),
                    source: std::io::Error::other("x"),
                }
                .to_string(),
                "cannot start a\\u{1b}[2J\\nb",
            ),
        ];
        for (message, expected) in rows {
            assert_eq!(message, expected);
        }
    }
}

mod promotion_records {
    use super::*;

    fn read(root: &Path, relative: &str) -> Result<String, Box<dyn Error>> {
        let path = root.join(relative);
        let text = fs::read_to_string(&path)?;
        assert!(!text.trim().is_empty(), "{relative} is empty");
        Ok(text)
    }

    fn row(text: &str, id: &str, verdict: &str) -> TestResult {
        let row = text
            .lines()
            .find(|line| line.starts_with(&format!("| {id} |")))
            .ok_or_else(|| format!("missing {id} verdict row"))?;
        assert_eq!(row.matches(verdict).count(), 2, "{id}: {row}");
        Ok(())
    }

    #[test]
    fn a14_evidence_and_blocker_records_are_consistent() -> TestResult {
        let repo = Repo::open(env!("CARGO_MANIFEST_DIR").into())?;
        let root = repo.root();
        for name in [
            "A14-t01-final-live.md",
            "A14-omp-final-live.md",
            "A14-claude-final-live.md",
            "A14-codex-final-live.md",
            "A14-zai-recheck.md",
            "A14-t13-model-live.md",
        ] {
            read(root, &format!("rewrite/evidence/{name}"))?;
        }
        for name in [
            "T01-codex.md",
            "T10-omp-kimi.md",
            "T11-omp-minimax.md",
            "T12-omp-mimo.md",
            "T13-claude-kimi.md",
            "T15-claude-minimax.md",
            "T16-claude-mimo.md",
            "T17-codex-kimi.md",
            "T19-codex-minimax.md",
            "T20-codex-mimo.md",
            "T21-omp-anthropic.md",
        ] {
            assert!(
                !root.join("rewrite/blockers").join(name).exists(),
                "promoted blocker remains: {name}"
            );
        }
        for name in [
            "T02-claude.md",
            "T04-muse.md",
            "T05-antigravity.md",
            "T06-minimax-code.md",
            "T07-mimo-code.md",
            "T08-kimi-code.md",
            "T22-omp-openai.md",
        ] {
            read(root, &format!("rewrite/blockers/{name}"))?;
        }

        let t01 = read(root, "rewrite/evidence/A14-t01-final-live.md")?;
        assert!(t01.contains("T01 passes on `jackin-docker` and `jackin-local`"));
        let omp = read(root, "rewrite/evidence/A14-omp-final-live.md")?;
        for id in ["T10", "T11", "T12", "T21"] {
            row(&omp, id, "**PASS**")?;
        }
        let claude = read(root, "rewrite/evidence/A14-claude-final-live.md")?;
        for id in ["T15", "T16"] {
            row(&claude, id, "**PASS**")?;
        }
        let codex = read(root, "rewrite/evidence/A14-codex-final-live.md")?;
        for id in ["T17", "T19", "T20"] {
            row(&codex, id, "**PASS**")?;
        }
        let zai = read(root, "rewrite/evidence/A14-zai-recheck.md")?;
        for id in ["T09", "T14", "T18"] {
            row(&zai, id, "**PASS**")?;
        }

        let supervised = read(root, "rewrite/evidence/A14-t13-model-live.md")?;
        for gateway in ["jackin-docker", "jackin-local"] {
            let row = supervised
                .lines()
                .find(|line| line.starts_with(&format!("| `{gateway}` |")))
                .ok_or_else(|| format!("missing {gateway} verdict row"))?;
            for required in [
                "**PASS**",
                "Model: kimi-for-coding",
                "T13-PTY-OK",
                "running 1",
            ] {
                assert!(row.contains(required), "{gateway}: missing {required:?}");
            }
        }
        assert!(supervised.contains("Auth token: ANTHROPIC_AUTH_TOKEN"));
        assert!(supervised.contains("https://api.kimi.ai/coding/"));
        assert!(!root.join("rewrite/blockers/T13-claude-kimi.md").exists());
        Ok(())
    }

    #[test]
    fn t03_live_record_distinguishes_models_and_closes_only_its_blocker() -> TestResult {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let evidence = fs::read_to_string(root.join("rewrite/evidence/A14-t03-live-final.md"))?;
        for required in [
            "**PASS**",
            "jackin-docker",
            "jackin-local",
            "grok-4.7",
            "grok-4.7-build",
            "OAuth2RefreshToken",
            "grok --trust",
            "GROK_SESSION_TOKEN",
            "XAI_API_KEY",
            "false-positive detector observation",
            "does not claim that no HTTP 402 occurred",
        ] {
            assert!(evidence.contains(required), "missing {required:?}");
        }
        assert!(!root.join("rewrite/blockers/T03-grok.md").exists());
        let t02 = fs::read_to_string(root.join("rewrite/blockers/T02-claude.md"))?;
        assert!(t02.contains("State: blocked-vendor."));
        assert!(t02.contains("Reason: vendor clarification pending."));
        Ok(())
    }
}
