use super::{
    WebviewChange,
    stream_observation::{INSTANCE, OTHER, Observation, capture},
};

use std::sync::LazyLock;

const MAX_INPUT_BYTES: usize = 32;
static OPERATIONS: LazyLock<[String; 16]> = LazyLock::new(|| {
    [
        format!("\x1b_Omount;n={INSTANCE},r=1,c=2\x1b\\"),
        format!("\x1b_Omount;n={OTHER},r=2,c=3\x1b\\"),
        format!("\x1b_Ounmount;n={INSTANCE}\x1b\\"),
        format!("\x1b_Ounmount;n={OTHER}\x1b\\"),
        "\x1b_Ounmount\x1b\\".to_owned(),
        "前e\u{301}".to_owned(),
        "\x1b[2;3H".to_owned(),
        "\x1b[3;5H".to_owned(),
        "\x1b_Oa=q,i=1,e=T,U=1\x1b\\".to_owned(),
        "\x1b_Oa=T,i=42,p=7,U=1,r=2,c=2;YQ==\x1b\\".to_owned(),
        "\x1b[2;2H\x1b[38;5;42;58;5;7m\u{10eeef}\u{305}\u{305}\u{10eeef}\x1b[0m".to_owned(),
        "\x1b[3;2H\x1b[38;5;42;58;5;7m\u{10eeef}\u{30d}\u{305}\u{10eeef}\x1b[0m".to_owned(),
        "\x1b_Oa=d,d=I,i=42,p=7\x1b\\".to_owned(),
        "\x1b_Oa=T,i=7,r=1,c=2,C=1,m=1;PGI+\x1b\\".to_owned(),
        "\x1b_Om=0;eDwvYj4=\x1b\\".to_owned(),
        "\x1b[?1049h\x1b[?1049l".to_owned(),
    ]
});

fn normalize(mut observed: Observation) -> Observation {
    // Native APC namespaces differ per Terminal even for identical PTY bytes.
    // Keep the placement serial (identity) and require a single owning namespace.
    let mut namespace = None;
    let mut instance = |id: &mut String| {
        if [INSTANCE, OTHER].contains(&id.as_str()) {
            return;
        }
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let (prefix, _) = id.split_at(16);
        let prefix = u64::from_str_radix(prefix, 16).unwrap();
        assert_eq!(*namespace.get_or_insert(prefix), prefix);
        id.replace_range(..16, "0000000000000000");
    };
    for placement in &mut observed.placements {
        instance(&mut placement.id);
    }
    for change in &mut observed.changes {
        match change {
            WebviewChange::Mounted { instance: id, .. }
            | WebviewChange::Unmounted { instance: Some(id) } => instance(id),
            WebviewChange::Unmounted { instance: None } => {}
            WebviewChange::Evicted { instances } => instances.iter_mut().for_each(&mut instance),
        }
    }
    observed
}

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

    let whole = normalize(capture(&output, [], true));
    assert_eq!(
        normalize(capture(&output, cuts.iter().copied(), true)),
        whole,
        "APC operation bytes {input:?}, read ends {cuts:?}",
    );
}
