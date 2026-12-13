use super::stream_observation::{INSTANCE, OTHER, observe};
use std::sync::LazyLock;

const MAX_INPUT_BYTES: usize = 32;
static OPERATIONS: LazyLock<[String; 8]> = LazyLock::new(|| {
    [
        format!("\x1b_Omount;n={INSTANCE},r=1,c=2\x1b\\"),
        format!("\x1b_Omount;n={OTHER},r=2,c=3\x1b\\"),
        format!("\x1b_Ounmount;n={INSTANCE}\x1b\\"),
        format!("\x1b_Ounmount;n={OTHER}\x1b\\"),
        "\x1b_Ounmount\x1b\\".to_owned(),
        "前e\u{301}".to_owned(),
        "\x1b[2;3H".to_owned(),
        "\x1b[3;5H".to_owned(),
    ]
});

/// Compare a bounded sequence of fixed APC and cursor operations across read boundaries.
pub fn check_apc_stream(input: &[u8]) {
    let input = &input[..input.len().min(MAX_INPUT_BYTES)];
    let mut output = Vec::new();
    let mut cuts = Vec::new();
    // Each pair selects an operation and a cut within or just after it.
    // A zero cut joins the operation with its neighbors.
    for &[opcode, cut] in input.as_chunks::<2>().0 {
        let operation = OPERATIONS[usize::from(opcode) % OPERATIONS.len()].as_bytes();
        if let Some(offset) = cut.checked_sub(1) {
            cuts.push(output.len() + 1 + usize::from(offset) % operation.len());
        }
        output.extend_from_slice(operation);
    }
    output.extend_from_slice(b"\x1b[6n");

    let whole = observe(&output, []);
    assert_eq!(
        observe(&output, cuts.iter().copied()),
        whole,
        "APC operation bytes {input:?}, read ends {cuts:?}",
    );
}
