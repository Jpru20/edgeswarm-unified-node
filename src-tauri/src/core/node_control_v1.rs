//! Development-only node-control policy, independent of OS and runtime.
//! This does not authenticate a control message, persist a journal, start a
//! process, cancel a task, or replace the existing task authorization checks.
#![allow(dead_code)]

const MAX_WIRE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode { Active, Draining, Suspended, Quarantined }

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Operation { None, RefreshModels, RestartWorker }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub hardware_id: String,
    pub revision: u64,
    pub lease_epoch: u64,
    pub mode: Mode,
    pub operation: Operation,
    pub command_id: Option<String>,
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Snapshot {
    fn valid(&self, hardware_id: &str) -> bool {
        if !lower_hex(hardware_id, 64) || self.hardware_id != hardware_id
            || self.revision > MAX_WIRE_INTEGER || self.lease_epoch > self.revision {
            return false;
        }
        if matches!(self.mode, Mode::Active | Mode::Quarantined)
            && self.operation != Operation::None { return false; }
        if self.revision == 0 {
            self.mode == Mode::Suspended && self.operation == Operation::None
                && self.command_id.is_none()
        } else {
            self.command_id.as_deref().map_or(false, |s| lower_hex(s, 32))
        }
    }
}

// Call only after authenticating the response and binding it to this node.
// Persist the accepted snapshot atomically BEFORE performing any side effect.
// The saved snapshot is never replaced by a failed validation.
pub fn validate_verified_snapshot(
    hardware_id: &str, previous: Option<&Snapshot>, incoming: &Snapshot,
) -> Result<(), &'static str> {
    if !incoming.valid(hardware_id) { return Err("invalid_control_snapshot"); }
    if let Some(old) = previous {
        if !old.valid(hardware_id) { return Err("invalid_persisted_control"); }
        if incoming.revision < old.revision || incoming.lease_epoch < old.lease_epoch {
            return Err("stale_control_snapshot");
        }
        if incoming.revision == old.revision {
            return if incoming == old { Ok(()) } else { Err("control_revision_conflict") };
        }
        if incoming.lease_epoch-old.lease_epoch > incoming.revision-old.revision
            || incoming.command_id == old.command_id {
            return Err("invalid_control_transition");
        }
        if (incoming.mode == Mode::Quarantined && old.mode != Mode::Quarantined
            || incoming.mode == Mode::Suspended && matches!(old.mode, Mode::Active | Mode::Draining))
            && incoming.lease_epoch == old.lease_epoch {
            return Err("missing_lease_fence");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalIntent { Running, UserStopped }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Worker { Stopped, Starting, ApprovedReady }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase { Started, Succeeded, Failed }

#[derive(Clone, Debug)]
pub struct Journal {
    pub hardware_id: String,
    pub revision: u64,
    pub command_id: String,
    pub operation: Operation,
    pub phase: Phase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Plan {
    KeepStopped,
    StopForLocalIntent,
    StopOwnedWorker,
    QuarantineStop,
    DrainExisting,
    RecoverOrphanedAttempts,
    StartApprovedWorker,
    AwaitReady,
    ServeApprovedWork,
    BeginMaintenance(Operation),
    ReconcileMaintenance,
    AwaitVerifiedResume,
    AwaitMaintenanceGrant,
    HoldInvalidState,
}

impl Plan {
    // Additional permission only. Existing task/lease/funding gates still apply.
    pub fn allows_new_work(self) -> bool { self == Plan::ServeApprovedWork }
}

pub struct Inputs<'a> {
    pub hardware_id: &'a str,
    pub local_intent: LocalIntent,
    pub verified_snapshot: Option<&'a Snapshot>,
    pub control_fresh: bool,
    // Fresh signed backend grant after authoritative idle checks.
    pub maintenance_granted: bool,
    pub worker: Worker,
    pub active_attempts: u32,
    pub journal: Option<&'a Journal>,
}

// No automatic maintenance retry. A Started journal must be reconciled after
// a crash, never treated as success. The caller must persist it before acting,
// enforce signed artifacts and existing leases, and keep the supervisor alive.
pub fn decide(i: Inputs<'_>) -> Plan {
    let stopped = i.worker == Worker::Stopped && i.active_attempts == 0;
    let stop = if stopped { Plan::KeepStopped } else { Plan::StopOwnedWorker };
    if let Some(s) = i.verified_snapshot {
        if s.valid(i.hardware_id) && s.mode == Mode::Quarantined {
            return if stopped { Plan::KeepStopped } else { Plan::QuarantineStop };
        }
    }
    if i.local_intent == LocalIntent::UserStopped {
        return if stopped { Plan::KeepStopped } else { Plan::StopForLocalIntent };
    }
    let s = match i.verified_snapshot {
        Some(s) if s.valid(i.hardware_id) => s,
        Some(_) => return Plan::HoldInvalidState,
        None => return if i.active_attempts > 0 { Plan::DrainExisting } else { stop },
    };
    if s.mode == Mode::Suspended && i.active_attempts > 0 {
        return Plan::StopOwnedWorker;
    }
    if let Some(j) = i.journal {
        if j.hardware_id != i.hardware_id || !lower_hex(&j.command_id, 32)
            || j.revision == 0 || j.revision > s.revision || j.operation == Operation::None
            || (j.revision == s.revision
                && (s.command_id.as_deref() != Some(j.command_id.as_str())
                    || j.operation != s.operation)) {
            return Plan::HoldInvalidState;
        }
        if j.phase == Phase::Started {
            return if i.active_attempts > 0 { Plan::DrainExisting } else { Plan::ReconcileMaintenance };
        }
    }
    if !i.control_fresh {
        return if i.active_attempts > 0 { Plan::DrainExisting } else { stop };
    }
    match s.mode {
        Mode::Active => match i.worker {
            Worker::Stopped if i.active_attempts > 0 => Plan::RecoverOrphanedAttempts,
            Worker::Stopped => Plan::StartApprovedWorker,
            Worker::Starting => Plan::AwaitReady,
            Worker::ApprovedReady => Plan::ServeApprovedWork,
        },
        Mode::Draining | Mode::Suspended => {
            if i.active_attempts > 0 { return Plan::DrainExisting; }
            if s.operation == Operation::None {
                if s.mode == Mode::Draining && i.worker == Worker::ApprovedReady {
                    return Plan::AwaitVerifiedResume;
                }
                return stop;
            }
            if i.journal.map_or(false, |j| j.revision == s.revision) {
                Plan::AwaitVerifiedResume
            } else if !i.maintenance_granted {
                Plan::AwaitMaintenanceGrant
            } else {
                Plan::BeginMaintenance(s.operation)
            }
        }
        Mode::Quarantined => unreachable!("quarantine handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HW: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fn snap(revision: u64, epoch: u64, mode: Mode, operation: Operation) -> Snapshot {
        Snapshot {
            hardware_id: HW.into(), revision, lease_epoch: epoch, mode, operation,
            command_id: if revision == 0 { None } else { Some(format!("{revision:032x}")) },
        }
    }
    fn input(s: &Snapshot) -> Inputs<'_> {
        Inputs { hardware_id: HW, local_intent: LocalIntent::Running,
            verified_snapshot: Some(s), control_fresh: true, maintenance_granted: true, worker: Worker::ApprovedReady,
            active_attempts: 0, journal: None }
    }
    fn journal(s: &Snapshot, phase: Phase) -> Journal {
        Journal { hardware_id: HW.into(), revision: s.revision,
            command_id: s.command_id.clone().unwrap(), operation: s.operation, phase }
    }

    #[test]
    fn snapshot_replay_and_identity_fences() {
        let a = snap(1,0,Mode::Active,Operation::None);
        let q = snap(2,1,Mode::Quarantined,Operation::None);
        assert!(validate_verified_snapshot(HW,None,&a).is_ok());
        assert!(validate_verified_snapshot(HW,Some(&a),&q).is_ok());
        assert!(validate_verified_snapshot(HW,Some(&q),&q).is_ok());
        assert_eq!(validate_verified_snapshot(HW,Some(&q),&a),Err("stale_control_snapshot"));
        let wrong = Snapshot { hardware_id: "b".repeat(64), ..a.clone() };
        assert_eq!(validate_verified_snapshot(HW,None,&wrong),Err("invalid_control_snapshot"));
        let conflict = Snapshot { mode: Mode::Draining, ..a.clone() };
        assert_eq!(validate_verified_snapshot(HW,Some(&a),&conflict),Err("control_revision_conflict"));
        let missing = snap(2,0,Mode::Quarantined,Operation::None);
        assert_eq!(validate_verified_snapshot(HW,Some(&a),&missing),Err("missing_lease_fence"));
        let resume = snap(3,1,Mode::Active,Operation::None);
        assert!(validate_verified_snapshot(HW,Some(&q),&resume).is_ok());
    }
    #[test]
    fn bootstrap_is_suspended_and_closed() {
        let s=snap(0,0,Mode::Suspended,Operation::None);
        assert!(validate_verified_snapshot(HW,None,&s).is_ok());
        assert_eq!(decide(input(&s)),Plan::StopOwnedWorker);
        assert!(!decide(input(&s)).allows_new_work());
    }
    #[test]
    fn user_stop_cannot_be_overridden_by_resume_or_maintenance() {
        for s in [snap(4,1,Mode::Active,Operation::None),
            snap(5,1,Mode::Draining,Operation::RefreshModels),
            snap(6,2,Mode::Suspended,Operation::RestartWorker)] {
            let mut i=input(&s);
            i.local_intent=LocalIntent::UserStopped;
            i.worker=Worker::Stopped;
            assert_eq!(decide(i),Plan::KeepStopped);
            let mut i=input(&s); i.local_intent=LocalIntent::UserStopped;
            assert_eq!(decide(i),Plan::StopForLocalIntent);
        }
    }
    #[test]
    fn quarantine_overrides_freshness_and_busy_worker() {
        let s=snap(4,2,Mode::Quarantined,Operation::None);
        let mut i=input(&s); i.active_attempts=2; i.control_fresh=false;
        assert_eq!(decide(i),Plan::QuarantineStop);
    }
    #[test]
    fn drain_preserves_current_work_but_not_admission() {
        let s=snap(3,0,Mode::Draining,Operation::None);
        let mut i=input(&s); i.active_attempts=2;
        assert_eq!(decide(i),Plan::DrainExisting);
        assert_eq!(decide(input(&s)),Plan::AwaitVerifiedResume);
        assert!(!decide(input(&s)).allows_new_work());
    }
    #[test]
    fn refresh_waits_for_idle_and_fresh_control() {
        let s=snap(3,0,Mode::Draining,Operation::RefreshModels);
        let mut i=input(&s); i.active_attempts=1;
        assert_eq!(decide(i),Plan::DrainExisting);
        let mut i=input(&s); i.control_fresh=false;
        assert_eq!(decide(i),Plan::StopOwnedWorker);
        let mut i=input(&s); i.maintenance_granted=false;
        assert_eq!(decide(i),Plan::AwaitMaintenanceGrant);
        assert_eq!(decide(input(&s)),Plan::BeginMaintenance(Operation::RefreshModels));
    }
    #[test]
    fn maintenance_journal_prevents_duplicate_execution() {
        let s=snap(3,0,Mode::Draining,Operation::RefreshModels);
        for (phase,expected) in [(Phase::Started,Plan::ReconcileMaintenance),
            (Phase::Succeeded,Plan::AwaitVerifiedResume),(Phase::Failed,Plan::AwaitVerifiedResume)] {
            let j=journal(&s,phase);
            let mut i=input(&s); i.journal=Some(&j);
            assert_eq!(decide(i),expected);
        }
        let j=journal(&s,Phase::Started);
        let next=snap(4,0,Mode::Active,Operation::None);
        let mut i=input(&next); i.journal=Some(&j);
        assert_eq!(decide(i),Plan::ReconcileMaintenance);
    }
    #[test]
    fn suspended_restart_does_not_restore_admission() {
        let s=snap(3,2,Mode::Suspended,Operation::RestartWorker);
        assert_eq!(decide(input(&s)),Plan::BeginMaintenance(Operation::RestartWorker));
        let j=journal(&s,Phase::Succeeded);
        let mut i=input(&s); i.journal=Some(&j);
        assert_eq!(decide(i),Plan::AwaitVerifiedResume);
        let mut i=input(&s); i.active_attempts=1;
        assert_eq!(decide(i),Plan::StopOwnedWorker);
    }
    #[test]
    fn invalid_journal_fails_closed() {
        let s=snap(3,0,Mode::Draining,Operation::RefreshModels);
        let j=Journal { command_id: "f".repeat(32), ..journal(&s,Phase::Succeeded) };
        let mut i=input(&s); i.journal=Some(&j);
        assert_eq!(decide(i),Plan::HoldInvalidState);
    }
    #[test]
    fn fresh_active_and_approved_ready_required() {
        let s=snap(4,1,Mode::Active,Operation::None);
        assert!(decide(input(&s)).allows_new_work());
        let mut i=input(&s); i.control_fresh=false;
        assert_eq!(decide(i),Plan::StopOwnedWorker);
        let mut i=input(&s); i.worker=Worker::Stopped;
        assert_eq!(decide(i),Plan::StartApprovedWorker);
        let mut i=input(&s); i.worker=Worker::Starting;
        assert_eq!(decide(i),Plan::AwaitReady);
        let mut i=input(&s); i.verified_snapshot=None;
        assert_eq!(decide(i),Plan::StopOwnedWorker);
        let mut i=input(&s); i.worker=Worker::Stopped; i.active_attempts=1;
        assert_eq!(decide(i),Plan::RecoverOrphanedAttempts);
    }
}
