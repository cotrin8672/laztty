use ghostty_vt_rs_sys as vt;
use std::{ffi::c_void, fmt::Write, fs, process::Command};

// Keep these Rust signatures paired with the C assertions below.
const _: unsafe extern "C" fn(
    vt::Terminal,
    *const u8,
    usize,
    u32,
    *mut vt::TerminalWriteStop,
) -> vt::Result::Type = vt::ghostty_terminal_vt_write_until;
type UnknownSequence =
    unsafe extern "C" fn(vt::Terminal, *mut c_void, *const vt::TerminalUnknownSequence);
const _: vt::TerminalUnknownSequenceFn = None::<UnknownSequence>;

const _: unsafe extern "C" fn(*const vt::GridRef, *mut vt::SizedText) -> vt::Result::Type =
    vt::ghostty_grid_ref_sized_text;
const _: unsafe extern "C" fn(vt::Row) -> bool = vt::ghostty_row_has_sized_text;
const _: unsafe extern "C" fn(vt::Terminal, bool) = vt::ghostty_terminal_set_text_sizing;
const _: unsafe extern "C" fn(vt::Terminal) -> bool = vt::ghostty_terminal_used_text_sizing;

#[test]
#[ignore = "requires Clang to compile the pinned C header"]
fn pinned_ghostty_headers_match_the_rust_bindings() {
    let Some(include) = option_env!("LAZTTY_GHOSTTY_ABI_INCLUDE") else {
        panic!("ghostty-vt-rs-sys did not export its C include path");
    };
    let target = env!("LAZTTY_GHOSTTY_ABI_TARGET");
    let mut c = String::from(
        r#"
#include <stddef.h>
#include <ghostty/vt.h>

typedef GhosttyResult (*WriteUntil)(
    GhosttyTerminal, const uint8_t *, size_t, uint32_t, GhosttyTerminalWriteStop *);
_Static_assert(_Generic(&ghostty_terminal_vt_write_until, WriteUntil: 1, default: 0),
               "ghostty_terminal_vt_write_until signature differs from Rust");

typedef void (*UnknownSequence)(GhosttyTerminal, void *, const GhosttyTerminalUnknownSequence *);
_Static_assert(_Generic((GhosttyTerminalUnknownSequenceFn)0, UnknownSequence: 1, default: 0),
               "GhosttyTerminalUnknownSequenceFn signature differs from Rust");

typedef void (*ProgressReport)(GhosttyTerminal, void *, const GhosttyTerminalProgressReport *);
_Static_assert(_Generic((GhosttyTerminalProgressReportFn)0, ProgressReport: 1, default: 0),
               "GhosttyTerminalProgressReportFn signature differs from Rust");

typedef void (*SemanticPrompt)(GhosttyTerminal, void *, const GhosttyTerminalSemanticPrompt *);
_Static_assert(_Generic((GhosttyTerminalSemanticPromptFn)0, SemanticPrompt: 1, default: 0),
               "GhosttyTerminalSemanticPromptFn signature differs from Rust");

typedef GhosttyResult (*SizedText)(const GhosttyGridRef *, GhosttySizedText *);
typedef bool (*HasSizedText)(GhosttyRow);
typedef void (*SetTextSizing)(GhosttyTerminal, bool);
typedef bool (*UsedTextSizing)(GhosttyTerminal);
_Static_assert(_Generic(&ghostty_grid_ref_sized_text, SizedText: 1, default: 0),
               "ghostty_grid_ref_sized_text signature differs from Rust");
_Static_assert(_Generic(&ghostty_row_has_sized_text, HasSizedText: 1, default: 0),
               "ghostty_row_has_sized_text signature differs from Rust");
_Static_assert(_Generic(&ghostty_terminal_set_text_sizing, SetTextSizing: 1, default: 0),
               "ghostty_terminal_set_text_sizing signature differs from Rust");
_Static_assert(_Generic(&ghostty_terminal_used_text_sizing, UsedTextSizing: 1, default: 0),
               "ghostty_terminal_used_text_sizing signature differs from Rust");
"#,
    );

    macro_rules! check_value {
        ($expr:expr, $value:expr $(,)?) => {{
            let expr = $expr;
            let value = $value;
            writeln!(
                c,
                r#"_Static_assert({expr} == {value}, "{expr} differs from Rust ({value})");"#
            )
            .unwrap();
        }};
    }
    macro_rules! check_layout {
        ($name:ident: $rust:ty, $($field:ident),+ $(,)?) => {{
            check_value!(concat!("sizeof(", stringify!($name), ")"), size_of::<$rust>());
            check_value!(concat!("_Alignof(", stringify!($name), ")"), align_of::<$rust>());
            $(check_value!(
                concat!("offsetof(", stringify!($name), ", ", stringify!($field), ")"),
                std::mem::offset_of!($rust, $field),
            );)+
        }};
    }

    // By-value and out-pointer layouts used for grid references and rendering.
    check_layout!(GhosttyPoint: vt::Point, tag, value);
    check_layout!(GhosttyPointCoordinate: vt::PointCoordinate, x, y);
    check_layout!(GhosttyGridRef: vt::GridRef, node, x, y);
    check_layout!(GhosttySizedText: vt::SizedText,
        text, len, cols, rows, x, y, numerator, denominator, valign, halign, text_span);
    check_layout!(GhosttySelection: vt::Selection, start, end, rectangle);
    check_layout!(GhosttyStyle: vt::Style, fg_color, bg_color, underline_color, flags, reserved);
    check_layout!(GhosttyTerminalScrollbar: vt::TerminalScrollbar, total, offset, len);

    // Out-pointer and callback layouts used for VT decoding and event delivery.
    check_layout!(GhosttyString: vt::String, ptr, len);
    check_layout!(GhosttyWriter: vt::Writer, write, userdata);
    check_layout!(GhosttyTerminalWriteStop: vt::TerminalWriteStop,
        size, consumed, reached, kind, introducer, end, byte);
    check_layout!(GhosttyTerminalUnknownSequence: vt::TerminalUnknownSequence, tag, value);
    check_layout!(GhosttyTerminalUnknownSequenceValue: vt::TerminalUnknownSequenceValue, apc, osc);
    check_layout!(GhosttyTerminalUnknownStringSequence: vt::TerminalUnknownStringSequence,
        truncated, content);
    check_layout!(GhosttyTerminalUnknownOscSequence: vt::TerminalUnknownOscSequence,
        truncated, content, terminator);
    check_layout!(GhosttyTerminalProgressReport: vt::TerminalProgressReport, state, progress);
    check_layout!(GhosttyTerminalSemanticPrompt: vt::TerminalSemanticPrompt,
        kind, prompt_kind, has_exit_code, exit_code, command, error);
    check_layout!(GhosttyClipboardWrite: vt::ClipboardWrite,
        location, contents, contents_len, name, granted, can_remember, ctx, reply);
    check_layout!(GhosttySysImage: vt::SysImage, width, height, data, data_len);

    check_value!("GHOSTTY_SUCCESS", vt::Result::SUCCESS);
    check_value!(
        "GHOSTTY_TERMINAL_DATA_SCROLLBAR",
        vt::TerminalData::SCROLLBAR
    );
    check_value!(
        "GHOSTTY_TERMINAL_DATA_SELECTION",
        vt::TerminalData::SELECTION
    );
    check_value!(
        "GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT",
        vt::TerminalOption::PROGRESS_REPORT
    );
    check_value!(
        "GHOSTTY_TERMINAL_OPT_SEMANTIC_PROMPT",
        vt::TerminalOption::SEMANTIC_PROMPT
    );
    check_value!(
        "GHOSTTY_TERMINAL_BOUNDARY_APC_START",
        vt::TerminalBoundary::APC_START
    );
    check_value!(
        "GHOSTTY_TERMINAL_BOUNDARY_APC_END",
        vt::TerminalBoundary::APC_END
    );
    check_value!(
        "GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_APC",
        vt::TerminalUnknownSequenceTag::GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_APC
    );
    check_value!(
        "GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_OSC",
        vt::TerminalUnknownSequenceTag::GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_OSC
    );

    let temp = tempfile::tempdir().unwrap();
    let probe = temp.path().join("ghostty_abi.c");
    fs::write(&probe, c).unwrap();
    let clang = std::env::var_os("LAZTTY_ABI_CLANG").unwrap_or_else(|| "clang".into());
    let output = Command::new(clang)
        .args(["-std=c11", "-Werror", "-fsyntax-only", "-DGHOSTTY_STATIC"])
        .arg(format!("--target={target}"))
        .arg("-I")
        .arg(include)
        .arg(probe)
        .output()
        .expect("run Clang or set LAZTTY_ABI_CLANG to its path");
    assert!(
        output.status.success(),
        "Ghostty ABI check failed for {target}, using {include}\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
}
