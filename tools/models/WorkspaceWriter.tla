----------------------- MODULE WorkspaceWriter -----------------------
EXTENDS Naturals
\* persistence/writer.rs: two layout generations, one terminal request.
\* Generation zero is an already published layout. Initial publication
\* and retry exhaustion are outside this safety check.
\* next_save drops a failed layout when a newer request arrives.
VARIABLES latest, retry, disk, barrier, snapshot, stopped

Init == /\ latest = 0 /\ retry = 0 /\ disk = 0
        /\ barrier = "none" /\ snapshot = 0 /\ stopped = FALSE

Layout(ok) ==
    /\ barrier = "none" /\ latest < 2
    /\ latest' = latest + 1
    /\ retry' = IF ok THEN 0 ELSE latest'
    /\ disk' = IF ok THEN latest' ELSE disk
    /\ UNCHANGED <<barrier, snapshot, stopped>>

RetryLayout ==
    /\ retry # 0 /\ disk' = retry /\ retry' = 0
    /\ UNCHANGED <<latest, barrier, snapshot, stopped>>

\* The first deletion or retryable seal cancels any ordinary retry.
Begin(kind, ok) ==
    /\ barrier = "none" /\ barrier' = kind /\ snapshot' = disk
    /\ retry' = 0
    /\ stopped' = ok /\ disk' = IF ok THEN kind ELSE disk
    /\ UNCHANGED latest

\* Failed terminal writes leave the writer parked. Late layouts must
\* not change the committed generation before a successful retry.
RetryTerminal ==
    /\ barrier # "none" /\ ~stopped
    /\ stopped' = TRUE /\ disk' = barrier
    /\ UNCHANGED <<latest, retry, barrier, snapshot>>

Next == Layout(TRUE) \/ Layout(FALSE) \/ RetryLayout
        \/ RetryTerminal
        \/ (\E kind \in {"deleted", "clean"}, ok \in BOOLEAN : Begin(kind, ok))

\* next_save rejects a seal during deletion. A failed retryable seal
\* rejects deletion in Phase::rejects_after_failed_seal.
TerminalFixed == [][barrier = "none" \/ barrier' = barrier]_barrier
NoStaleRetry == retry = 0 \/ retry = latest
BarrierHolds == barrier # "none" =>
                disk = (IF stopped THEN barrier ELSE snapshot)
======================================================================
