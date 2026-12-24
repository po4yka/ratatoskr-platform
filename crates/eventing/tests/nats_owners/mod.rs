//! Who owns each durable of the deployed ACL, and who feeds it. Written out as data, so a change of
//! the configuration alone fails `deployed_nats_config.rs`.

#![allow(clippy::panic, reason = "assertions in a test binary")]

pub(crate) const CMD: &str = "ratatoskr_commands";
pub(crate) const EVT: &str = "ratatoskr_events";

/// Every durable, the identity that owns it and the stream it lives on. EDGE owns the three that
/// Platform consumes itself, listed separately because no other identity may even describe them.
pub(crate) const OWNERS: [(&str, &str, &str); 41] = [
    ("TELEGRAM", EVT, "ratatoskr_telegram_notifications"),
    ("X", CMD, "ratatoskr_x_browser_capture"),
    ("X", EVT, "ratatoskr_x_extractor_reports"),
    ("INSTAGRAM", CMD, "ratatoskr_instagram_browser_capture"),
    ("THREADS", CMD, "threads_browser_capture"),
    ("EXTRACTOR", CMD, "ratatoskr_extractor_capture"),
    ("EXTRACTOR", EVT, "ratatoskr_extractor_render_awaits"),
    ("EXTRACTOR_BROWSER_WORKER", CMD, "ratatoskr_browser_worker"),
    ("KNOWLEDGE", CMD, "ratatoskr_knowledge_channel_recap"),
    ("KNOWLEDGE", EVT, "ratatoskr_knowledge_documents"),
    ("KNOWLEDGE", EVT, "ratatoskr_knowledge_social_sources"),
    ("KNOWLEDGE", EVT, "ratatoskr_knowledge_ai_archive"),
    ("KNOWLEDGE", EVT, "ratatoskr_knowledge_repository_requests"),
    ("KNOWLEDGE", EVT, "ratatoskr_knowledge_notes_files"),
    ("KNOWLEDGE", EVT, "ratatoskr_knowledge_notes_vaults"),
    ("GITHUB", CMD, "ratatoskr_github_sync_requests"),
    ("EXTRACTOR", CMD, "ratatoskr_extractor_operation_cancels"),
    ("KNOWLEDGE", CMD, "ratatoskr_knowledge_operation_cancels"),
    ("CHATGPT", CMD, "ratatoskr_chatgpt_operation_cancels"),
    ("CLAUDE", CMD, "ratatoskr_claude_operation_cancels"),
    ("GITHUB", EVT, "ratatoskr_github_analysis_completed"),
    ("GITHUB", EVT, "ratatoskr_github_analysis_failed"),
    ("GITHUB", EVT, "ratatoskr_github_policy_acknowledged"),
    ("VAULT", CMD, "ratatoskr_vault_backup_policy"),
    ("NOTES", CMD, "ratatoskr_notes_write_requests"),
    ("SITES", CMD, "ratatoskr_sites_release_builds"),
    ("SITES", EVT, "ratatoskr_sites_note_changes"),
    ("SITES", EVT, "ratatoskr_sites_vault_disconnections"),
    ("SITES", EVT, "ratatoskr_sites_approvals"),
    (
        "CHANNEL_DIGESTS",
        CMD,
        "ratatoskr_channel_digest_subscriptions",
    ),
    ("CHANNEL_DIGESTS", CMD, "ratatoskr_channel_digest_runs"),
    (
        "CHANNEL_DIGESTS",
        CMD,
        "ratatoskr_channel_digest_schedule_occurrences",
    ),
    (
        "CHANNEL_DIGESTS",
        EVT,
        "ratatoskr_channel_digest_recap_completed",
    ),
    (
        "CHANNEL_DIGESTS",
        EVT,
        "ratatoskr_channel_digest_recap_failed",
    ),
    ("CHATGPT", EVT, "ratatoskr_chatgpt_deletion_acks"),
    ("CLAUDE", EVT, "ratatoskr_claude_deletion_acks"),
    ("X", EVT, "ratatoskr_x_deletion_acks"),
    ("INSTAGRAM", EVT, "ratatoskr_instagram_deletion_acks"),
    ("THREADS", EVT, "ratatoskr_threads_deletion_acks"),
    ("EDGE", EVT, "platform_ai_archive_chatgpt_projection"),
    ("EDGE", EVT, "platform_ai_archive_claude_projection"),
];

/// Durables only Edge may describe. `platform_edge_projection` and
/// `platform_notes_conflict_projection` are created by Edge's own consumers, so they may not exist
/// on this broker, which does not change who is refused.
pub(crate) const EDGE_ONLY: [(&str, &str); 2] = [
    (EVT, "platform_edge_projection"),
    (EVT, "platform_notes_conflict_projection"),
];

/// The raised notification. Only the identities that list it may publish it.
pub(crate) const NOTIFICATION: &str = "evt.platform.notification.raised.v1";

/// Where each durable's test message comes from: the identity allowed to publish to its filter, and
/// one concrete subject that matches it.
pub(crate) fn source_of(durable: &str) -> (&'static str, &'static str) {
    match durable {
        "ratatoskr_x_browser_capture" => ("EDGE", "cmd.x.capture.requested.v1"),
        "ratatoskr_instagram_browser_capture" => ("EDGE", "cmd.instagram.capture.requested.v1"),
        "threads_browser_capture" => ("EDGE", "cmd.threads.capture.requested.v1"),
        "ratatoskr_extractor_capture" => ("EDGE", "cmd.content.capture.requested.v1"),
        "ratatoskr_browser_worker" => ("EDGE", "cmd.content.render.requested.v1"),
        "ratatoskr_knowledge_channel_recap" => {
            ("EDGE", "cmd.knowledge.channel_digest_recap.requested.v1")
        }
        "ratatoskr_github_sync_requests" => ("EDGE", "cmd.github.sync.requested.v1"),
        "ratatoskr_extractor_operation_cancels"
        | "ratatoskr_knowledge_operation_cancels"
        | "ratatoskr_chatgpt_operation_cancels"
        | "ratatoskr_claude_operation_cancels" => {
            ("EDGE", "cmd.platform.operation.cancel_requested.v1")
        }
        "ratatoskr_vault_backup_policy" => ("EDGE", "cmd.vault.backup_policy.apply_requested.v1"),
        "ratatoskr_notes_write_requests" => ("EDGE", "cmd.notes.file.write_requested.v1"),
        "ratatoskr_sites_release_builds" => ("EDGE", "cmd.sites.release.build_requested.v1"),
        "ratatoskr_sites_approvals" => ("EDGE", "evt.platform.site_approval.changed.v1"),
        "ratatoskr_sites_vault_disconnections" => ("NOTES", "evt.notes.vault.disconnected.v1"),
        "ratatoskr_channel_digest_subscriptions" => {
            ("EDGE", "cmd.channel_digest.subscription.set_requested.v1")
        }
        "ratatoskr_channel_digest_runs" => ("EDGE", "cmd.channel_digest.run.requested.v1"),
        "ratatoskr_channel_digest_schedule_occurrences" => (
            "EDGE",
            "cmd.channel_digest.schedule.occurrence_requested.v1",
        ),
        "ratatoskr_knowledge_documents" => ("EXTRACTOR", "evt.content.document.extracted.v1"),
        "ratatoskr_x_extractor_reports" => ("EXTRACTOR", "evt.platform.operation.reported.v1"),
        "ratatoskr_extractor_render_awaits" => (
            "EXTRACTOR_BROWSER_WORKER",
            "evt.content.render.completed.v1",
        ),
        "ratatoskr_knowledge_social_sources" => ("X", "evt.social.source.captured.v1"),
        "ratatoskr_knowledge_ai_archive" => ("CHATGPT", "evt.ai_archive.archive.imported.v1"),
        "ratatoskr_knowledge_repository_requests" => {
            ("GITHUB", "evt.knowledge.repository_analysis.requested.v1")
        }
        "ratatoskr_knowledge_notes_files" | "ratatoskr_sites_note_changes" => {
            ("NOTES", "evt.notes.file.changed.v1")
        }
        "ratatoskr_knowledge_notes_vaults" => ("NOTES", "evt.notes.vault.connected.v1"),
        "ratatoskr_github_analysis_completed" => (
            "KNOWLEDGE",
            "evt.knowledge.repository_analysis.completed.v1",
        ),
        "ratatoskr_github_analysis_failed" => {
            ("KNOWLEDGE", "evt.knowledge.repository_analysis.failed.v1")
        }
        "ratatoskr_github_policy_acknowledged" => {
            ("VAULT", "evt.vault.backup_policy.acknowledged.v1")
        }
        "ratatoskr_channel_digest_recap_completed" => (
            "KNOWLEDGE",
            "evt.knowledge.channel_digest_recap.completed.v1",
        ),
        "ratatoskr_channel_digest_recap_failed" => {
            ("KNOWLEDGE", "evt.knowledge.channel_digest_recap.failed.v1")
        }
        "ratatoskr_chatgpt_deletion_acks"
        | "ratatoskr_claude_deletion_acks"
        | "ratatoskr_x_deletion_acks"
        | "ratatoskr_instagram_deletion_acks"
        | "ratatoskr_threads_deletion_acks" => {
            ("KNOWLEDGE", "evt.knowledge.deletion.acknowledged.v1")
        }
        other => panic!("no message source is defined for {other}"),
    }
}
