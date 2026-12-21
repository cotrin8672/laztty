//! Owner policy for shared application parents and private storage.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    SharedParent,
    PrivateDirectory,
    PrivateFile,
}

pub(crate) const PARENT_MANAGERS: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];

pub(crate) fn owner_allowed(kind: Kind, owner: &str, user: &str) -> bool {
    // These principals already have permission to manage shared parents.
    // An elevated Windows token can default to the Administrators owner.
    owner == user || (kind == Kind::SharedParent && PARENT_MANAGERS.contains(&owner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_policy_all_kinds_and_sid_categories() {
        let user = "S-1-5-21-100-200-300-1000";
        for (owner, expected) in [
            (user, [true, true, true]),
            ("S-1-5-32-544", [true, false, false]),
            ("S-1-5-18", [true, false, false]),
            ("S-1-5-21-100-200-300-1001", [false, false, false]),
            ("S-1-1-0", [false, false, false]),
            ("S-1-5-32-545", [false, false, false]),
        ] {
            for (kind, expected) in [
                Kind::SharedParent,
                Kind::PrivateDirectory,
                Kind::PrivateFile,
            ]
            .into_iter()
            .zip(expected)
            {
                assert_eq!(
                    owner_allowed(kind, owner, user),
                    expected,
                    "{kind:?}: {owner}"
                );
            }
        }
    }
}
