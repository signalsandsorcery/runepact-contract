//! Verifies language-agnostic Runepact 1.0 conformance vectors across `golden/`,
//! `forward-compat/`, `ladder-fallback/`, and `hostile/`.
#![forbid(unsafe_code)]

use runepact_core::{
    ConsumerCapabilities, RunepactWork, resolve_realization, verify_reader, verify_writer,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VectorCase {
    expect_reader: String,
    expect_writer: Option<String>,
    expected_baseline_rung_index: Option<usize>,
    expected_symbolic_only_rung_index: Option<usize>,
    work: RunepactWork,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostileCase {
    name: String,
    expect_reader: String,
    work: RunepactWork,
}

fn check_reader_result(res: Result<(), runepact_core::CoreError>, expected: &str, label: &str) {
    if expected == "ok" {
        assert!(res.is_ok(), "{label}: expected ok, got {res:?}");
    } else {
        let err = res.expect_err(&format!("{label}: expected error {expected}, got ok"));
        assert_eq!(err.code.as_str(), expected, "{label}: wrong error code");
    }
}

#[test]
fn golden_two_node_adaptive_vector() {
    let raw = include_str!("../../../conformance/v1_open_protocol/golden/two_node_adaptive.json");
    let case: VectorCase = serde_json::from_str(raw).unwrap();
    check_reader_result(
        verify_reader(&case.work, &[]),
        &case.expect_reader,
        "golden reader",
    );
    if let Some(exp_w) = &case.expect_writer {
        check_reader_result(verify_writer(&case.work), exp_w, "golden writer");
    }
}

#[test]
fn forward_compat_future_minor_and_unknown_fields_vector() {
    let raw = include_str!(
        "../../../conformance/v1_open_protocol/forward-compat/future_minor_and_unknown_fields.json"
    );
    let case: VectorCase = serde_json::from_str(raw).unwrap();
    check_reader_result(
        verify_reader(&case.work, &[]),
        &case.expect_reader,
        "forward-compat reader",
    );
    if let Some(exp_w) = &case.expect_writer {
        check_reader_result(verify_writer(&case.work), exp_w, "forward-compat writer");
    }
    // Preserves unknown top-level and node fields across round-trip serialization.
    assert!(case.work.extensions.contains_key("futureTopLevelField"));
    assert!(
        case.work.nodes[0]
            .extensions
            .contains_key("futureNodeField")
    );
}

#[test]
fn five_rung_ladder_fallback_vector() {
    let raw =
        include_str!("../../../conformance/v1_open_protocol/ladder-fallback/five_rung_ladder.json");
    let case: VectorCase = serde_json::from_str(raw).unwrap();
    check_reader_result(
        verify_reader(&case.work, &[]),
        &case.expect_reader,
        "ladder reader",
    );
    if let Some(exp_w) = &case.expect_writer {
        check_reader_result(verify_writer(&case.work), exp_w, "ladder writer");
    }
    let ladder = &case.work.nodes[0].realizations;
    let (base_idx, _) =
        resolve_realization(ladder, &ConsumerCapabilities::baseline_audio_player(), 0).unwrap();
    assert_eq!(Some(base_idx), case.expected_baseline_rung_index);

    let (sym_idx, _) =
        resolve_realization(ladder, &ConsumerCapabilities::symbolic_only(), 0).unwrap();
    assert_eq!(Some(sym_idx), case.expected_symbolic_only_rung_index);
}

#[test]
fn hostile_invalid_cases_vectors() {
    let raw = include_str!("../../../conformance/v1_open_protocol/hostile/invalid_cases.json");
    let cases: Vec<HostileCase> = serde_json::from_str(raw).unwrap();
    assert_eq!(cases.len(), 5);
    for c in &cases {
        check_reader_result(verify_reader(&c.work, &[]), &c.expect_reader, &c.name);
    }
}

#[test]
fn python_sdk_v1_open_archive_opens_in_rust_container_reader() {
    use std::path::Path;
    use std::process::Command;

    let py_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../python");
    if !py_root.join("runepact/pack.py").exists() {
        return;
    }
    // Windows' Python has no `python3`; there that name opens the Store.
    let python = if cfg!(windows) { "python" } else { "python3" };
    let out = Command::new(python)
        .args([
            "-EB",
            "-c",
            "import sys; from runepact import Pack; from array import array; \
             p = Pack('py-rust-interop', extensions_used=['runepact.visual_glyphs.v1']); \
             p.add_scene('dawn', array('h', [1200, -1200] * 24000), bpm=120, energy=0.4); \
             p.add_scene('surge', array('h', [2400, -2400] * 24000), bpm=120, energy=0.85); \
             p.add_transition('dawn', 'surge', array('h', [800, -800] * 4800)); \
             sys.stdout.buffer.write(p.to_v1_open_bytes())",
        ])
        .current_dir(&py_root)
        .output()
        .expect("Python must run");
    assert!(
        out.status.success(),
        "python pack failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let opened = runepact_container::open_sasplay_archive(&out.stdout, &[])
        .expect("Rust runepact-container must open Python-packed 1.0.0 archive");
    verify_writer(&opened.work).expect("Python-packed 1.0.0 manifest must pass Rust verify_writer");
    assert_eq!(opened.work.work_id, "py-rust-interop");
    assert_eq!(opened.work.nodes.len(), 2);
    assert!(opened.member("audio/clip-dawn.flac").is_some());
    assert!(opened.member("audio/dawn-to-surge.flac").is_some());
}
