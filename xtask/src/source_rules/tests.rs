use super::*;
use crate::tests::temporary_test_root;

fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("test path has a parent"))
        .expect("test directory should be created");
    fs::write(path, contents).expect("test source should be written");
}

fn findings(source: &str) -> Vec<(usize, &'static str)> {
    scan_source(Path::new("src/sample.rs"), source.as_bytes())
        .expect("test source should lex")
        .unbounded_channels
}

#[test]
fn detects_each_unbounded_constructor_form() {
    let source = "fn a() {\n    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u8>();\n}\n\
                  fn b() { let _ = futures::channel::mpsc::unbounded::<u8>(); }\n\
                  fn c() { let _ = crossbeam_channel::unbounded(); }\n\
                  fn d() { let _ = std::sync::mpsc::channel::<Vec<u8>>(); }\n\
                  fn e() { let _ = unbounded_channel (); }\n";
    assert_eq!(
        findings(source),
        vec![
            (2, "unbounded_channel"),
            (4, "::unbounded"),
            (5, "::unbounded"),
            (6, "mpsc::channel()"),
            (7, "unbounded_channel"),
        ]
    );
}

#[test]
fn detects_split_calls_and_imports_of_unbounded_constructors() {
    let source = "use crossbeam_channel::unbounded;\n\
                  use std::sync::mpsc::channel;\n\
                  use tokio::sync::mpsc::unbounded_channel as uc;\n\
                  pub use tokio::sync::mpsc::unbounded_channel;\n\
                  use std::sync::mpsc::{channel as std_channel, Sender};\n\
                  use std::{\n    sync::{mpsc::{Receiver, channel}},\n};\n\
                  use ::std::sync::mpsc::*;\n\
                  fn f() {\n    let _ = std::sync::mpsc::\n        channel();\n\
                  \x20   let _ = tokio::sync::mpsc::\n        unbounded_channel::<u8>\n        ();\n}\n";
    assert_eq!(
        findings(source),
        vec![
            (1, "use …::unbounded"),
            (2, "use std::sync::mpsc::channel"),
            (3, "use …::unbounded_channel"),
            (4, "use …::unbounded_channel"),
            (5, "use std::sync::mpsc::channel"),
            (7, "use std::sync::mpsc::channel"),
            (9, "use std::sync::mpsc::channel"),
            (12, "mpsc::channel()"),
            (14, "unbounded_channel"),
        ]
    );
}

#[test]
fn ignores_bounded_imports_and_bounded_split_calls() {
    let source = "use tokio::sync::mpsc::channel;\n\
                  use tokio::sync::mpsc::{self, channel as bounded, UnboundedSender};\n\
                  use std::sync::mpsc::{sync_channel, Sender, self};\n\
                  use std::sync::mpsc;\n\
                  use futures::channel::mpsc::channel;\n\
                  use crate::queue::{unbounded_capacity, Unbounded};\n\
                  fn f() {\n    let _ = mpsc::\n        channel(8);\n    let _ = channel(1);\n}\n";
    assert_eq!(findings(source), Vec::new());
}

#[test]
fn ignores_bounded_channels_comments_and_literals() {
    let hashed_raw_string = "let raw = r#\"crossbeam::unbounded() \"still a string\"\"#;";
    assert_eq!(findings(hashed_raw_string), Vec::new());
    let source = r#"
use tokio::sync::mpsc::{self, channel, UnboundedReceiver};
// let (tx, rx) = mpsc::unbounded_channel();
/* nested /* unbounded_channel() */ mpsc::channel() */
/// Docs mention `mpsc::unbounded_channel()`.
fn f<'a>(label: &'a str) -> char {
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    let (s, r) = std::sync::mpsc::sync_channel(1);
    let text = "unbounded_channel()";
    let bytes = br"mpsc::channel()";
    let quote = '"';
    let unbounded = 3;
    my_unbounded_channel(unbounded);
    'x'
}
"#;
    assert_eq!(findings(source), Vec::new());
}

#[test]
fn exempts_inline_cfg_test_modules_but_not_other_cfg_test_items() {
    let source = "fn production() {}\n\
                  #[cfg(test)]\n#[allow(clippy::pedantic)]\npub(crate) mod tests {\n    \
                  fn helper() { let _ = tokio::sync::mpsc::unbounded_channel::<u8>(); }\n}\n\
                  #[cfg(test)]\nfn helper() { let _ = tokio::sync::mpsc::unbounded_channel::<u8>(); }\n";
    assert_eq!(findings(source), vec![(8, "unbounded_channel")]);
}

#[test]
fn records_top_level_out_of_line_test_modules() {
    let scan = scan_source(
        Path::new("src/storage/ledger.rs"),
        b"#[cfg(test)]\nmod seal_checks;\n#[cfg(test)]\n#[path = \"ledger/extra.rs\"]\nmod extra;\n\
          mod inner {\n    #[cfg(test)]\n    mod nested;\n}\n",
    )
    .expect("test source should lex");
    assert_eq!(
        scan.test_module_roots,
        vec![
            PathBuf::from("src/storage/ledger/seal_checks.rs"),
            PathBuf::from("src/storage/ledger/seal_checks"),
            PathBuf::from("src/storage/ledger/extra.rs"),
        ]
    );
    let crate_root = scan_source(Path::new("src/lib.rs"), b"#[cfg(test)]\nmod fixtures;\n")
        .expect("test source should lex");
    assert_eq!(
        crate_root.test_module_roots,
        vec![
            PathBuf::from("src/fixtures.rs"),
            PathBuf::from("src/fixtures")
        ]
    );
}

#[test]
fn classifies_test_files_by_name_and_directory() {
    for path in [
        "src/tests.rs",
        "src/oauth/trading_tests.rs",
        "src/storage/ledger_seal/phased/tests.rs",
        "src/storage/tests/corruption.rs",
        "tests/e2e/harness.rs",
    ] {
        assert!(is_test_path(Path::new(path)), "{path} is test code");
    }
    for path in [
        "src/lib.rs",
        "src/tests_support.rs",
        "src/contests.rs",
        "build.rs",
    ] {
        assert!(!is_test_path(Path::new(path)), "{path} is production code");
    }
}

#[test]
fn unterminated_literal_fails_closed() {
    let error = scan_source(Path::new("src/broken.rs"), b"fn f() { let s = \"open; }")
        .expect_err("unterminated string must fail closed");
    assert!(error.contains("src/broken.rs"));
    assert!(error.contains("fail closed"));
}

#[test]
fn verify_bounded_channels_reports_production_and_exempts_test_code() {
    let root = temporary_test_root("bounded-channels");
    let member = root.join("crates/member");
    let unbounded = "fn f() { let _ = tokio::sync::mpsc::unbounded_channel::<u8>(); }\n";
    write(
        &member,
        "src/lib.rs",
        "#[cfg(test)]\nmod fixtures;\nmod queue;\n",
    );
    write(&member, "src/fixtures.rs", unbounded);
    write(&member, "src/fixtures/deep.rs", unbounded);
    write(&member, "src/queue/tests.rs", unbounded);
    write(&member, "src/queue/phased_tests.rs", unbounded);
    write(&member, "tests/integration.rs", unbounded);
    write(&member, "target/debug/generated.rs", unbounded);
    write(
        &member,
        "src/queue.rs",
        "fn f() { let _ = tokio::sync::mpsc::channel::<u8>(8); }\n",
    );
    assert_eq!(
        verify_bounded_channels(&root, std::slice::from_ref(&member)),
        Ok(())
    );

    write(&member, "src/queue.rs", unbounded);
    let error = verify_bounded_channels(&root, std::slice::from_ref(&member))
        .expect_err("production unbounded channel must fail");
    assert!(error.contains("crates/member/src/queue.rs:1: `unbounded_channel`"));
    assert!(error.contains("RT-BP-001"));
    for exempt in [
        "fixtures",
        "queue/tests.rs",
        "phased_tests.rs",
        "integration.rs",
        "target",
    ] {
        assert!(
            !error.contains(exempt),
            "{exempt} is test code or build output"
        );
    }

    fs::remove_dir_all(root).expect("test root should be removed");
}
