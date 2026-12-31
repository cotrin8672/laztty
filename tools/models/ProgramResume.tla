------------------------ MODULE ProgramResume ------------------------
EXTENDS Naturals
\* session/program/start.rs: two views review the same saved program.
\* The live lock is released while the writer consumes the record.
VARIABLES offers, reserved, saved, pending, frozen, starts

Init == /\ offers = {1, 2} /\ reserved = 0 /\ saved = TRUE
        /\ pending = "none" /\ frozen = FALSE /\ starts = 0

Approve(i) ==
    /\ i \in offers /\ saved /\ reserved = 0 /\ ~frozen
    /\ offers' = offers \ {i} /\ reserved' = reserved + 1
    /\ UNCHANGED <<saved, pending, frozen, starts>>

Claim(ok) ==
    /\ reserved > 0 /\ reserved' = reserved - 1
    /\ saved' = (saved /\ ~ok)
    /\ pending' = IF ok THEN "program" ELSE pending
    /\ UNCHANGED <<offers, frozen, starts>>

\* A failed launch or freeze after claim leaves only the default shell.
Fallback ==
    /\ pending = "program" /\ pending' = "shell"
    /\ UNCHANGED <<offers, reserved, saved, frozen, starts>>

\* Model the launch decision, not process creation after the freeze check.
Start ==
    /\ pending # "none" /\ ~frozen
    /\ pending' = "none" /\ starts' = starts + 1
    /\ UNCHANGED <<offers, reserved, saved, frozen>>

FreezeOrThaw ==
    /\ frozen' = ~frozen
    /\ UNCHANGED <<offers, reserved, saved, pending, starts>>

Next == (\E i \in offers : Approve(i)) \/ Claim(TRUE) \/ Claim(FALSE)
        \/ Fallback \/ Start \/ FreezeOrThaw

SingleReservation == reserved <= 1
SingleStart == starts <= 1
\* Offers are consumed at approval. A claim already submitted may
\* complete while frozen, but a new one must not begin.
SafeApproval == [][~frozen /\ saved]_offers
SafeStart == [][~frozen /\ ~saved]_starts
======================================================================
