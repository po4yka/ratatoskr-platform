//! The reads below `/v1/vault`: `docs/specs/read-routes.md` of `ratatoskr-vault`.

use std::collections::BTreeMap;

use platform_api_doc::{ResponseDoc, RouteDoc};
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, answers, every_member, id, read};

/// One repository or wiki that Vault keeps for the user.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultMirror {
    /// The identity in Vault. It stays when the repository gets another name.
    pub mirror_id: Uuid,
    /// `repository` or `wiki`.
    pub kind: String,
    /// For a wiki, the mirror of its repository.
    pub parent_mirror_id: Option<Uuid>,
    /// The `id` of the repository below `/v1/gh/repositories`. A wiki has the one of its repository.
    pub repository_id: Option<Uuid>,
    /// Owner and name, or `null` when no policy named them.
    pub full_name: Option<String>,
    /// The state, for example `cloning`, `healthy`, `degraded` or `paused`. Only `healthy` means that
    /// the policy is met.
    pub state: String,
    /// Why the state is `degraded`, a code that starts with `vault.`.
    pub failure_code: Option<String>,
    /// What the user wants to be kept.
    pub policy: VaultPolicy,
    /// When Vault first heard of the repository. The listing follows this time.
    pub added_at: WireTimestamp,
    /// The space of the mirror on the host, without its snapshots.
    pub size_bytes: Option<u64>,
    /// The end of the last fetch that succeeded. It is not the age of the backup.
    pub last_fetch_at: Option<WireTimestamp>,
    /// The newest kept snapshot, checked or not.
    pub last_snapshot: Option<VaultLastSnapshot>,
    /// The newest check of a snapshot, passed or failed. The snapshot can be deleted since.
    pub last_check: Option<VaultCheck>,
    /// The newest kept snapshot whose last check passed. Show this one as the age of the backup.
    pub last_verified_snapshot: Option<VaultVerifiedSnapshot>,
    /// The newest kept snapshot that is complete in an S3 storage.
    pub last_copy: Option<VaultCopy>,
    /// The newest restore drill, passed or failed. The snapshot can be deleted since.
    pub last_drill: Option<VaultLastDrill>,
}

/// What the user wants to be kept of a repository.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent flags of the policy contract"
)]
pub struct VaultPolicy {
    /// How much is kept, for example `git_mirror`. `none` when the repository left the policy.
    pub level: String,
    /// How often the mirror is fetched, for example `daily`.
    pub cadence: String,
    /// Whether the user pinned the repository.
    pub pinned: bool,
    /// Whether the wiki is wanted.
    pub include_wiki: bool,
    /// Whether the releases are wanted.
    pub include_releases: bool,
    /// Whether the issues are wanted.
    pub include_issues: bool,
}

/// The newest snapshot of a mirror.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultLastSnapshot {
    /// The snapshot.
    pub snapshot_id: Uuid,
    /// When it was built.
    pub created_at: WireTimestamp,
    /// Its bytes, with the LFS objects and without the manifest.
    pub size_bytes: u64,
    /// Whether it has LFS objects.
    pub includes_lfs: bool,
}

/// A check of the stored bytes of a snapshot.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultCheck {
    /// The snapshot.
    pub snapshot_id: Uuid,
    /// `passed` or `failed`.
    pub outcome: String,
    /// Why it failed, for example `hash_mismatch` or `timed_out`.
    pub failure_code: Option<String>,
    /// When it ended.
    pub finished_at: WireTimestamp,
}

/// A snapshot that passed its last check.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultVerifiedSnapshot {
    /// The snapshot.
    pub snapshot_id: Uuid,
    /// When it was built.
    pub created_at: WireTimestamp,
    /// When its last check passed.
    pub verified_at: WireTimestamp,
    /// Its bytes, with the LFS objects and without the manifest.
    pub size_bytes: u64,
    /// Whether it has LFS objects.
    pub includes_lfs: bool,
}

/// The copy of a snapshot in an S3 storage.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultCopy {
    /// The snapshot.
    pub snapshot_id: Uuid,
    /// When its last object was there.
    pub copied_at: WireTimestamp,
    /// The oldest time at which one of its objects was last read back and compared.
    pub verified_at: WireTimestamp,
}

/// The newest restore drill of a mirror or a snapshot.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultLastDrill {
    /// The drill.
    pub drill_id: Uuid,
    /// The snapshot that it restored.
    pub snapshot_id: Uuid,
    /// `passed` or `failed`.
    pub outcome: String,
    /// Why it failed.
    pub failure_code: Option<String>,
    /// When it ended.
    pub finished_at: WireTimestamp,
}

/// One kept snapshot of a mirror.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultSnapshot {
    /// The snapshot.
    pub snapshot_id: Uuid,
    /// When it was built. The listing follows this time.
    pub created_at: WireTimestamp,
    /// The state, for example `built` or `restorable`.
    pub state: String,
    /// Its bytes, with the LFS objects and without the manifest.
    pub size_bytes: u64,
    /// Whether it has LFS objects.
    pub includes_lfs: bool,
    /// Its newest check, passed or failed.
    pub last_check: Option<VaultCheck>,
    /// Its copy, when it is complete in an S3 storage.
    pub last_copy: Option<VaultCopy>,
    /// Its newest restore drill, passed or failed.
    pub last_drill: Option<VaultLastDrill>,
    /// What protects it from deletion now, the oldest first.
    pub pins: Vec<VaultPin>,
}

/// What protects a snapshot from deletion.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultPin {
    /// The pin. The command of the operator that releases it takes this identity.
    pub pin_id: Uuid,
    /// `operator`, `user` or `replaced_history`.
    pub source: String,
    /// Since when it protects the snapshot.
    pub pinned_at: WireTimestamp,
}

/// One restore drill: Vault restored a snapshot and compared the result.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultDrill {
    /// The drill.
    pub drill_id: Uuid,
    /// The mirror of the snapshot.
    pub mirror_id: Uuid,
    /// `repository` or `wiki`.
    pub kind: String,
    /// Owner and name, or `null` when no policy named them.
    pub full_name: Option<String>,
    /// The snapshot. It can be deleted since.
    pub snapshot_id: Uuid,
    /// Where the bytes came from: `local`, or `replica` for the S3 storage.
    pub source: String,
    /// `passed` or `failed`.
    pub outcome: String,
    /// Why it failed, for example `ref_mismatch` or `disk_full`.
    pub failure_code: Option<String>,
    /// The number of refs that the snapshot has.
    pub expected_refs: u64,
    /// The number of refs that came back.
    pub restored_refs: u64,
    /// Whether the LFS objects came back, or `null` when the snapshot has none.
    pub lfs_restored: Option<bool>,
    /// When it began.
    pub started_at: WireTimestamp,
    /// When it ended. The listing follows this time.
    pub finished_at: WireTimestamp,
}

/// The mirrors of the user by state, and the space of Vault.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultOverview {
    /// The mirrors of the user, with the wikis.
    pub mirrors: u64,
    /// How many of them are in each state. Every state is there, also with 0.
    pub states: BTreeMap<String, u64>,
    /// The space of all users together, not only of this one.
    pub space: VaultSpace,
}

/// The space that Vault uses for all users together, because they share the budgets.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultSpace {
    /// The mirrors of all users.
    pub mirrors: VaultUsage,
    /// The snapshots of all users. Equal bytes count once.
    pub snapshots: VaultUsage,
}

/// Used and allowed space, for all users together.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct VaultUsage {
    /// The space in use, without the reservations of running work.
    pub used_bytes: u64,
    /// The budget, or `null` when none is configured.
    pub budget_bytes: Option<u64>,
}

const TAG: &str = "vault";

const NO_ROUTE: &str = "This deployment does not serve the route.";
const NO_MIRROR: &str = "The user has no such mirror.";
const MIRRORS_ANSWERS: &[ResponseDoc] = &answers("VaultMirrorPage", NO_ROUTE);
const MIRROR_ANSWERS: &[ResponseDoc] = &answers("VaultMirror", NO_MIRROR);
const SNAPSHOTS_ANSWERS: &[ResponseDoc] = &answers("VaultSnapshotPage", NO_MIRROR);
const DRILLS_ANSWERS: &[ResponseDoc] = &answers("VaultDrillPage", NO_ROUTE);
const OVERVIEW_ANSWERS: &[ResponseDoc] = &answers("VaultOverview", NO_ROUTE);

pub(super) const DOCS: [RouteDoc; 5] = [
    read(
        "/v1/vault/mirrors",
        "listVaultMirrors",
        "List the backed up repositories",
        "The repositories and wikis that Vault keeps for the user, the one that it heard of last first. A repository that left the policy can stay in the list with the level `none`.",
        TAG,
        &[LIMIT, CURSOR],
        MIRRORS_ANSWERS,
    ),
    read(
        "/v1/vault/mirrors/{mirror_id}",
        "readVaultMirror",
        "Read one backed up repository",
        "One mirror of the user, with its newest snapshot, check, copy and restore drill. A successful fetch is not a backup: `last_verified_snapshot` is the age of the backup.",
        TAG,
        &[id("mirror_id", "The `mirror_id` of a mirror.")],
        MIRROR_ANSWERS,
    ),
    read(
        "/v1/vault/mirrors/{mirror_id}/snapshots",
        "listVaultSnapshots",
        "List the snapshots of a repository",
        "The snapshots of one mirror whose bytes Vault keeps, newest first. Failed, quarantined, expired and deleted ones are not in the list.",
        TAG,
        &[
            id("mirror_id", "The `mirror_id` of a mirror."),
            LIMIT,
            CURSOR,
        ],
        SNAPSHOTS_ANSWERS,
    ),
    read(
        "/v1/vault/drills",
        "listVaultDrills",
        "List the restore drills",
        "The restore drills of the user's mirrors, the one that ended last first. A drill stays in the list after its snapshot was deleted.",
        TAG,
        &[LIMIT, CURSOR],
        DRILLS_ANSWERS,
    ),
    read(
        "/v1/vault/overview",
        "readVaultOverview",
        "Read the state of the backups",
        "The number of the user's mirrors in each state, and the space of Vault. The space counts the mirrors and snapshots of ALL users, because they share the budgets.",
        TAG,
        &[],
        OVERVIEW_ANSWERS,
    ),
];

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<Page<VaultMirror>>();
    generator.subschema_for::<Page<VaultSnapshot>>();
    generator.subschema_for::<Page<VaultDrill>>();
    generator.subschema_for::<VaultOverview>();
}
