//! Test-only instrumentation for prohibited filesystem and Git-object access.
//!
//! The probe records calls at the shared containment boundaries and at the
//! reviewed native adapter for opaque observation. It is compiled only in
//! crate unit tests on Windows and Linux. A forbidden call fails through a
//! dedicated test-only error and is recorded; the operation is not executed.

use super::contained::ReadError;
use super::opaque::OpaqueKind;
use gix::ObjectId;
use gix::objs::Kind;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FsOp {
    Read,
    List,
    ObserveEntry,
    ObserveOpaque,
}

impl FsOp {
    const fn index(self) -> usize {
        match self {
            Self::Read => 0,
            Self::List => 1,
            Self::ObserveEntry => 2,
            Self::ObserveOpaque => 3,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::List => "list",
            Self::ObserveEntry => "observe-entry",
            Self::ObserveOpaque => "observe-opaque",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FsContext {
    Ordinary,
    Opaque {
        expected: OpaqueKind,
        symlinks: Option<bool>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativePurpose {
    ObserveMetadata,
    QueryMetadata,
    VerifyName,
    ReadLeafData,
    LinkPayload,
    EnumerateDirectory,
    DescendantOpen,
}

impl NativePurpose {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::ObserveMetadata => "observe-metadata",
            Self::QueryMetadata => "query-metadata",
            Self::VerifyName => "verify-name",
            Self::ReadLeafData => "read-leaf-data",
            Self::LinkPayload => "read-link-payload",
            Self::EnumerateDirectory => "enumerate-directory",
            Self::DescendantOpen => "open-descendant",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeCall {
    pub(crate) purpose: NativePurpose,
    pub(crate) open_flags: u32,
    pub(crate) access_mask: u32,
    pub(crate) resolution_flags: u32,
    pub(crate) object_attributes: u32,
    pub(crate) creation_options: u32,
    pub(crate) disposition: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpaqueMutation {
    RemoveNoFollow,
    ReadSurrogate,
    LinkPayloadRead,
    EnumerateGitlink,
    DescendantOpen,
}

impl OpaqueMutation {
    pub(crate) const ALL: [Self; 5] = [
        Self::RemoveNoFollow,
        Self::ReadSurrogate,
        Self::LinkPayloadRead,
        Self::EnumerateGitlink,
        Self::DescendantOpen,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::RemoveNoFollow => "remove-no-follow",
            Self::ReadSurrogate => "read-surrogate",
            Self::LinkPayloadRead => "link-payload-read",
            Self::EnumerateGitlink => "enumerate-gitlink",
            Self::DescendantOpen => "descendant-open",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ViolationKind {
    Fs(FsOp),
    Object,
    Native,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Violation {
    pub(crate) kind: ViolationKind,
    pub(crate) path: Option<String>,
    pub(crate) object: Option<ObjectId>,
    pub(crate) reason: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FsCallRecord {
    pub(crate) op: FsOp,
    pub(crate) path: String,
    pub(crate) allowed: bool,
    pub(crate) context: FsContext,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObjectCallRecord {
    pub(crate) id: ObjectId,
    pub(crate) kind: Kind,
    pub(crate) allowed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NativeCallRecord {
    pub(crate) path: String,
    pub(crate) call: NativeCall,
    pub(crate) allowed: bool,
    pub(crate) attributed: bool,
    pub(crate) reason: Option<&'static str>,
}

struct FsRule {
    op: FsOp,
    path: String,
    subtree: bool,
}

impl FsRule {
    fn matches(&self, relative: &str) -> bool {
        if self.subtree {
            relative == self.path
                || relative
                    .strip_prefix(&self.path)
                    .is_some_and(|tail| tail.starts_with('/'))
        } else {
            relative == self.path
        }
    }
}

#[derive(Default)]
struct ProbeState {
    armed: bool,
    fs_rules: Vec<FsRule>,
    forbidden_objects: Vec<ObjectId>,
    violations: Vec<Violation>,
    fs_calls: Vec<FsCallRecord>,
    object_calls: Vec<ObjectCallRecord>,
    native_calls: Vec<NativeCallRecord>,
    executed_calls: Vec<NativeCallRecord>,
    allowed_fs: [usize; 4],
    denied_fs: [usize; 4],
    allowed_objects: usize,
    denied_objects: usize,
    native_dispatches: usize,
    native_allowed: usize,
    native_denied: usize,
    native_executed: usize,
    active_opaque_paths: Vec<String>,
    pending_mutation: Option<OpaqueMutation>,
}

thread_local! {
    static PROBE: RefCell<ProbeState> = RefCell::new(ProbeState::default());
}

/// Arms a fresh probe on this thread. Dropping the guard disarms it.
pub(crate) struct ProbeGuard {
    _private: (),
}

pub(crate) fn arm() -> ProbeGuard {
    PROBE.with(|probe| {
        *probe.borrow_mut() = ProbeState {
            armed: true,
            ..ProbeState::default()
        };
    });
    ProbeGuard { _private: () }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBE.with(|probe| {
            let mut state = probe.borrow_mut();
            state.armed = false;
            state.fs_rules.clear();
            state.forbidden_objects.clear();
            state.active_opaque_paths.clear();
            state.pending_mutation = None;
        });
    }
}

/// Clears recorded calls, violations, counters and pending mutations while
/// preserving the armed flag, active observation attribution and rules.
pub(crate) fn reset() {
    PROBE.with(|probe| {
        let mut state = probe.borrow_mut();
        state.violations.clear();
        state.fs_calls.clear();
        state.object_calls.clear();
        state.native_calls.clear();
        state.executed_calls.clear();
        state.allowed_fs = [0; 4];
        state.denied_fs = [0; 4];
        state.allowed_objects = 0;
        state.denied_objects = 0;
        state.native_dispatches = 0;
        state.native_allowed = 0;
        state.native_denied = 0;
        state.native_executed = 0;
        state.pending_mutation = None;
    });
}

/// Forbids one filesystem boundary operation on an exact relative path. A path
/// ending with `/` forbids the named directory and every descendant.
pub(crate) fn forbid_fs(op: FsOp, path: &str) {
    let (path, subtree) = path
        .strip_suffix('/')
        .map_or((path, false), |prefix| (prefix, true));
    PROBE.with(|probe| {
        probe.borrow_mut().fs_rules.push(FsRule {
            op,
            path: path.to_owned(),
            subtree,
        });
    });
}

pub(crate) fn forbid_object(id: ObjectId) {
    PROBE.with(|probe| {
        probe.borrow_mut().forbidden_objects.push(id);
    });
}

pub(crate) fn inject_opaque_mutation(mutation: OpaqueMutation) {
    PROBE.with(|probe| {
        probe.borrow_mut().pending_mutation = Some(mutation);
    });
}

pub(crate) fn take_opaque_mutation() -> Option<OpaqueMutation> {
    PROBE.with(|probe| probe.borrow_mut().pending_mutation.take())
}

pub(crate) struct OpaqueAttributionGuard {
    path: String,
}

/// Attributes native operations during one opaque observation to its logical path.
pub(crate) fn attribute_opaque_call(relative: &str) -> OpaqueAttributionGuard {
    PROBE.with(|probe| {
        probe
            .borrow_mut()
            .active_opaque_paths
            .push(relative.to_owned());
    });
    OpaqueAttributionGuard {
        path: relative.to_owned(),
    }
}

impl Drop for OpaqueAttributionGuard {
    fn drop(&mut self) {
        PROBE.with(|probe| {
            let mut state = probe.borrow_mut();
            if state
                .active_opaque_paths
                .last()
                .is_some_and(|active| active == &self.path)
            {
                state.active_opaque_paths.pop();
            } else if let Some(index) = state
                .active_opaque_paths
                .iter()
                .rposition(|active| active == &self.path)
            {
                state.active_opaque_paths.remove(index);
            }
        });
    }
}

pub(crate) fn before_fs(op: FsOp, relative: &str, context: FsContext) -> Result<(), ReadError> {
    PROBE.with(|probe| {
        let mut state = probe.borrow_mut();
        if !state.armed {
            return Ok(());
        }
        let forbidden = state
            .fs_rules
            .iter()
            .any(|rule| rule.op == op && rule.matches(relative));
        if forbidden {
            state.denied_fs[op.index()] += 1;
            state.fs_calls.push(FsCallRecord {
                op,
                path: relative.to_owned(),
                allowed: false,
                context,
            });
            state.violations.push(Violation {
                kind: ViolationKind::Fs(op),
                path: Some(relative.to_owned()),
                object: None,
                reason: "prohibited-filesystem-access",
            });
            Err(ReadError::SeamProhibited)
        } else {
            state.allowed_fs[op.index()] += 1;
            state.fs_calls.push(FsCallRecord {
                op,
                path: relative.to_owned(),
                allowed: true,
                context,
            });
            Ok(())
        }
    })
}

pub(crate) fn before_object(id: ObjectId, kind: Kind) -> Result<(), &'static str> {
    PROBE.with(|probe| {
        let mut state = probe.borrow_mut();
        if !state.armed {
            return Ok(());
        }
        let forbidden = state.forbidden_objects.contains(&id);
        state.object_calls.push(ObjectCallRecord {
            id,
            kind,
            allowed: !forbidden,
        });
        if forbidden {
            state.denied_objects += 1;
            state.violations.push(Violation {
                kind: ViolationKind::Object,
                path: None,
                object: Some(id),
                reason: "prohibited-object-access",
            });
            Err("seam-prohibited-object-access")
        } else {
            state.allowed_objects += 1;
            Ok(())
        }
    })
}

/// Records a native request immediately before dispatch and refuses invalid or
/// unattributed requests. Test mutations use this same check.
pub(crate) fn native_dispatch(
    original_path: &str,
    call: NativeCall,
    invalid_reason: Option<&'static str>,
) -> Result<(), ReadError> {
    PROBE.with(|probe| {
        let mut state = probe.borrow_mut();
        if !state.armed {
            return match invalid_reason {
                Some(_) => Err(ReadError::SeamProhibited),
                None => Ok(()),
            };
        }
        state.native_dispatches += 1;
        let attributed = state
            .active_opaque_paths
            .last()
            .is_some_and(|active| active == original_path);
        let reason = if attributed {
            invalid_reason
        } else {
            Some("unattributed-opaque-native-operation")
        };
        if let Some(reason) = reason {
            state.native_denied += 1;
            state.native_calls.push(NativeCallRecord {
                path: original_path.to_owned(),
                call,
                allowed: false,
                attributed,
                reason: Some(reason),
            });
            state.violations.push(Violation {
                kind: ViolationKind::Native,
                path: Some(original_path.to_owned()),
                object: None,
                reason,
            });
            Err(ReadError::SeamProhibited)
        } else {
            state.native_allowed += 1;
            state.native_calls.push(NativeCallRecord {
                path: original_path.to_owned(),
                call,
                allowed: true,
                attributed: true,
                reason: None,
            });
            Ok(())
        }
    })
}

/// Records the actual native dispatch immediately before the platform call.
/// A missing hook leaves `native_executed_count` at zero.
pub(crate) fn native_executed(original_path: &str, call: NativeCall) -> Result<(), ReadError> {
    PROBE.with(|probe| {
        let mut state = probe.borrow_mut();
        if !state.armed {
            return Ok(());
        }
        let attributed = state
            .active_opaque_paths
            .last()
            .is_some_and(|active| active == original_path);
        if !attributed {
            state.native_denied += 1;
            state.native_calls.push(NativeCallRecord {
                path: original_path.to_owned(),
                call,
                allowed: false,
                attributed: false,
                reason: Some("unattributed-opaque-native-operation"),
            });
            state.violations.push(Violation {
                kind: ViolationKind::Native,
                path: Some(original_path.to_owned()),
                object: None,
                reason: "unattributed-opaque-native-operation",
            });
            return Err(ReadError::SeamProhibited);
        }
        state.native_executed += 1;
        state.executed_calls.push(NativeCallRecord {
            path: original_path.to_owned(),
            call,
            allowed: true,
            attributed: true,
            reason: None,
        });
        Ok(())
    })
}

pub(crate) fn violations() -> Vec<Violation> {
    PROBE.with(|probe| probe.borrow().violations.clone())
}

pub(crate) fn violation_count() -> usize {
    PROBE.with(|probe| probe.borrow().violations.len())
}

pub(crate) fn fs_calls() -> Vec<FsCallRecord> {
    PROBE.with(|probe| probe.borrow().fs_calls.clone())
}

pub(crate) fn object_calls() -> Vec<ObjectCallRecord> {
    PROBE.with(|probe| probe.borrow().object_calls.clone())
}

pub(crate) fn native_calls() -> Vec<NativeCallRecord> {
    PROBE.with(|probe| probe.borrow().native_calls.clone())
}

pub(crate) fn executed_calls() -> Vec<NativeCallRecord> {
    PROBE.with(|probe| probe.borrow().executed_calls.clone())
}

pub(crate) fn allowed_fs_count(op: FsOp) -> usize {
    PROBE.with(|probe| probe.borrow().allowed_fs[op.index()])
}

pub(crate) fn denied_fs_count(op: FsOp) -> usize {
    PROBE.with(|probe| probe.borrow().denied_fs[op.index()])
}

pub(crate) fn allowed_object_count() -> usize {
    PROBE.with(|probe| probe.borrow().allowed_objects)
}

pub(crate) fn denied_object_count() -> usize {
    PROBE.with(|probe| probe.borrow().denied_objects)
}

pub(crate) fn native_dispatch_count() -> usize {
    PROBE.with(|probe| probe.borrow().native_dispatches)
}

pub(crate) fn native_allowed_count() -> usize {
    PROBE.with(|probe| probe.borrow().native_allowed)
}

pub(crate) fn native_denied_count() -> usize {
    PROBE.with(|probe| probe.borrow().native_denied)
}

pub(crate) fn native_executed_count() -> usize {
    PROBE.with(|probe| probe.borrow().native_executed)
}
