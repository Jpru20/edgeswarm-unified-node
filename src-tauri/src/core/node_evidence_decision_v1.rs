#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceState {
    Supported,
    AllowedUnknown,
    MissingEvidence,
    ConflictingEvidence,
    RequiresJudgment,
    Contradicted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextAction {
    Retrieve,
    Reason,
    Verify,
    Reject,
    Unresolved,
}

pub fn decide(
    requirements: &[EvidenceState],
    retrieval_available: bool,
    reasoning_available: bool,
) -> NextAction {
    use EvidenceState::*;

    if requirements.is_empty() {
        return NextAction::Unresolved;
    }

    if requirements.contains(&Contradicted) {
        return NextAction::Reject;
    }

    if requirements.iter().any(|s| {
        matches!(s, MissingEvidence | ConflictingEvidence)
    }) {
        return if retrieval_available {
            NextAction::Retrieve
        } else {
            NextAction::Unresolved
        };
    }

    if requirements.contains(&RequiresJudgment) {
        return if reasoning_available {
            NextAction::Reason
        } else {
            NextAction::Unresolved
        };
    }

    NextAction::Verify
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_execution_decisions() {
        use EvidenceState::*;

        let cases = [
            (vec![Supported], true, true, NextAction::Verify),
            (vec![Supported, AllowedUnknown], true, true, NextAction::Verify),
            (vec![MissingEvidence], true, true, NextAction::Retrieve),
            (vec![RequiresJudgment], true, true, NextAction::Reason),
            (vec![ConflictingEvidence], true, true, NextAction::Retrieve),
            (vec![RequiresJudgment, MissingEvidence], true, true, NextAction::Retrieve),
            (vec![Contradicted, RequiresJudgment], true, true, NextAction::Reject),
            (vec![MissingEvidence], false, true, NextAction::Unresolved),
            (vec![RequiresJudgment], true, false, NextAction::Unresolved),
            (vec![], true, true, NextAction::Unresolved),
        ];

        for (states, retrieval, reasoning, expected) in cases {
            assert_eq!(
                decide(&states, retrieval, reasoning),
                expected
            );
        }
    }

    #[test]
    #[ignore = "Replay captured collection evidence"]
    fn captured_collection_decisions() {
        use EvidenceState::*;
        use serde_json::Value;

        let path = std::path::PathBuf::from(
            std::env::var("HOME").unwrap()
        ).join("swarm-collection-resolution-v1.json");

        let rows: Value = serde_json::from_slice(
            &std::fs::read(path).unwrap()
        ).unwrap();

        for row in rows.as_array().unwrap() {
            let unresolved = row["unresolved"].as_array().unwrap();

            let location = if unresolved.iter().any(|v| v == "location") {
                MissingEvidence
            } else {
                Supported
            };

            let budget = if row["price"].as_str().is_some() {
                RequiresJudgment
            } else {
                MissingEvidence
            };

            let action = decide(&[location, budget], true, true);

            println!(
                "ACTIVITY={} | LOCATION={:?} | BUDGET={:?} | ACTION={:?}",
                row["title"].as_str().unwrap(),
                location, budget, action
            );
        }
    }
}
