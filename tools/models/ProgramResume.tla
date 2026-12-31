------------------------ MODULE ProgramResume ------------------------
EXTENDS Naturals
\* session/program/start.rs: two views review the same saved program.
\* The live lock is released while the writer consumes the record.
VARIABLES offers, reserved, saved, pending, frozen, starts, unsafeStart

Init == /\ offers = {1, 2} /\ reserved = FALSE /\ saved = TRUE
        /\ pending = "none" /\ frozen = FALSE /\ starts = 0 /\ unsafeStart = FALSE

Approve(i) ==
    /\ i \in offers /\ saved /\ ~reserved /\ ~frozen
    /\ offers' = offers \ {i} /\ reserved' = TRUE
    /\ UNCHANGED <<saved, pending, frozen, starts, unsafeStart>>

Claim(ok) ==
    /\ reserved /\ reserved' = FALSE
    /\ saved' = ~ok /\ pending' = IF ok THEN "program" ELSE "none"
    /\ UNCHANGED <<offers, frozen, starts, unsafeStart>>

\* A failed launch or freeze after claim leaves only the default shell.
Fallback ==
    /\ pending = "program" /\ pending' = "shell"
    /\ UNCHANGED <<offers, reserved, saved, frozen, starts, unsafeStart>>

Start ==
    /\ pending # "none" /\ ~frozen
    /\ pending' = "none" /\ starts' = starts + 1
    /\ unsafeStart' = (frozen \/ saved)
    /\ UNCHANGED <<offers, reserved, saved, frozen>>

FreezeOrThaw ==
    /\ frozen' = ~frozen
    /\ UNCHANGED <<offers, reserved, saved, pending, starts, unsafeStart>>

Next == (\E i \in offers : Approve(i)) \/ Claim(TRUE) \/ Claim(FALSE)
        \/ Fallback \/ Start \/ FreezeOrThaw

SingleStart == starts <= 1
SafeStart == ~unsafeStart
======================================================================
