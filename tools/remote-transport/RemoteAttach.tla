-------------------------- MODULE RemoteAttach --------------------------
EXTENDS Naturals
\* Two attempts for one window. An old transport can outlive the GUI's
\* timeout. Each attempt can claim exactly one path before it can attach.
Attempts == 1..2
VARIABLES ticket, ssh, quic, active, current, displayed, attached

Init == /\ ticket = Attempts
        /\ ssh = {} /\ quic = {}
        /\ attached = {} /\ active = 0 /\ current = 1 /\ displayed = 0

Claim(i) ==
    /\ i \in ticket /\ i <= current
    /\ ticket' = ticket \ {i}
    /\ \/ /\ ssh' = ssh \cup {i} /\ UNCHANGED quic
       \/ /\ quic' = quic \cup {i} /\ UNCHANGED ssh
       \/ UNCHANGED <<ssh, quic>>  \* EOF or expiry
    /\ UNCHANGED <<active, current, displayed, attached>>

Attach(i) ==
    /\ i \in (ssh \cup quic) /\ i > active /\ i \notin attached
    /\ active' = i /\ attached' = attached \cup {i}
    /\ UNCHANGED <<ticket, ssh, quic, current, displayed>>

Retry == /\ current = 1 /\ current' = 2 /\ displayed' = 0
         /\ UNCHANGED <<ticket, ssh, quic, active, attached>>

Paint(i) == /\ i = current /\ i = active
            /\ displayed' = i
            /\ UNCHANGED <<ticket, ssh, quic, current, active, attached>>

\* Dropping an obsolete Attachment must not remove its successor.
Detach(i) == /\ i \in (ssh \cup quic)
             /\ attached' = attached \ {i}
             /\ ssh' = ssh \ {i} /\ quic' = quic \ {i}
             /\ active' = IF i = active THEN 0 ELSE active
             /\ displayed' = IF displayed = i THEN 0 ELSE displayed
             /\ UNCHANGED <<ticket, current>>

Next == Retry \/ \E i \in Attempts : Claim(i) \/ Attach(i) \/ Paint(i) \/ Detach(i)
Exclusive == ssh \cap quic = {}
InputSafe == displayed = 0 \/ (displayed = current /\ displayed = active)
NewestSurvives == 2 \in attached => active = 2
=============================================================================
