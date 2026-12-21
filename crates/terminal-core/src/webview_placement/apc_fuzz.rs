use super::stream_observation::capture;

const MAX_INPUT_BYTES: usize = 32;
const OPERATIONS: [&str; 16] = [
    "\x1b_Oa=T,i=8,p=1,c=2,r=1,C=1;YQ==\x1b\\",
    "\x1b_Oa=T,i=9,p=2,c=3,r=2,C=1;Yg==\x1b\\",
    "\x1b_Oa=d,d=i,i=8,p=1\x1b\\",
    "\x1b_Oa=d,d=I,i=9,p=2\x1b\\",
    "\x1b_Oa=d,d=a\x1b\\",
    "前e\u{301}",
    "\x1b[2;3H",
    "\x1b[3;5H",
    "\x1b_Oa=q,i=1,e=T,U=1\x1b\\",
    "\x1b_Oa=T,i=42,p=7,U=1,r=2,c=2;YQ==\x1b\\",
    "\x1b[2;2H\x1b[38;5;42;58;5;7m\u{10eeef}\u{305}\u{305}\u{10eeef}\x1b[0m",
    "\x1b[3;2H\x1b[38;5;42;58;5;7m\u{10eeef}\u{30d}\u{305}\u{10eeef}\x1b[0m",
    "\x1b_Oa=d,d=I,i=42,p=7\x1b\\",
    "\x1b_Oa=T,i=7,r=1,c=2,C=1,m=1;PGI+\x1b\\",
    "\x1b_Om=0;eDwvYj4=\x1b\\",
    "\x1b[?1049h\x1b[?1049l",
];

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
    assert_eq!(
        capture(&output, cuts.iter().copied()),
        capture(&output, []),
        "APC operation bytes {input:?}, read ends {cuts:?}",
    );
}
