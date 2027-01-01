------------------------ MODULE ProgramResume ------------------------
EXTENDS Naturals
\* session/program/start.rs: two interchangeable views, one offer each.
\* A program and its fallback shell share a single launch permission.
\* The live lock is released while the writer consumes the record.
VARIABLES offers, reserved, saved, pending, frozen, starts

Init == /\ offers = 2 /\ reserved = 0 /\ saved = TRUE
        /\ pending = FALSE /\ frozen = FALSE /\ starts = 0

Approve ==
    /\ offers > 0 /\ saved /\ reserved = 0 /\ ~frozen
    /\ offers' = offers - 1 /\ reserved' = reserved + 1
    /\ UNCHANGED <<saved, pending, frozen, starts>>

Claim(ok) ==
    /\ reserved > 0 /\ reserved' = reserved - 1
    /\ saved' = (saved /\ ~ok)
    /\ pending' = (pending \/ ok)
    /\ UNCHANGED <<offers, frozen, starts>>

\* Model the launch decision, not process creation after the freeze check.
Start ==
    /\ pending /\ ~frozen
    /\ pending' = FALSE /\ starts' = starts + 1
    /\ UNCHANGED <<offers, reserved, saved, frozen>>

FreezeOrThaw ==
    /\ frozen' = ~frozen
    /\ UNCHANGED <<offers, reserved, saved, pending, starts>>

Next == Approve \/ Claim(TRUE) \/ Claim(FALSE) \/ Start \/ FreezeOrThaw

SingleReservation == reserved <= 1
SingleStart == starts <= 1
\* Offers are consumed at approval. A claim already submitted may
\* complete while frozen, but a new one must not begin.
SafeApproval == [][~frozen /\ saved]_offers
SafeStart == [][~frozen /\ ~saved]_starts
======================================================================
