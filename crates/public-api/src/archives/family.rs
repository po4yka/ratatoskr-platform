//! What differs between the two kinds of archives that Edge takes for a service.
//!
//! An AI archive comes from a paired export agent or from the browser of the user, and a Data Export
//! of a social account from any client of the user. Everything else is one path: [`super`] and
//! [`crate::uploads`].

use platform_core::FailureKind;
use platform_identity::{DeviceKind, SessionKind};
use ratatoskr_ai_archive_contracts::platform_receipt;
use ratatoskr_social_contracts::data_export_receipt;
use uuid::Uuid;

use crate::{ApiState, Principal};

const OPERATION_KIND: &str = "ai_archive.import";

/// One kind of archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    /// The export of an AI provider.
    AiArchive,
    /// The Data Export of a social account.
    SocialExport,
}

/// Who an archive belongs to: its user, and the archive of an export agent also to its device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) user_id: Uuid,
    pub(crate) device_id: Option<Uuid>,
}

impl Family {
    /// The family of a provider of either one.
    pub(crate) fn of(provider: &str) -> Option<Self> {
        [Self::AiArchive, Self::SocialExport]
            .into_iter()
            .find(|family| family.takes(provider))
    }

    pub(crate) fn takes(self, provider: &str) -> bool {
        match self {
            Self::AiArchive => matches!(provider, "chatgpt" | "claude"),
            Self::SocialExport => matches!(provider, "instagram" | "threads"),
        }
    }

    pub(crate) const fn base(self) -> &'static str {
        match self {
            Self::AiArchive => "/v1/ai-archives",
            Self::SocialExport => "/v1/social-exports",
        }
    }

    pub(crate) const fn operation_kind(self) -> &'static str {
        match self {
            Self::AiArchive => OPERATION_KIND,
            Self::SocialExport => data_export_receipt::IMPORT_OPERATION_KIND,
        }
    }

    pub(crate) const fn audit_action(self) -> &'static str {
        match self {
            Self::AiArchive => "ai_archive.prepare",
            Self::SocialExport => "social_export.prepare",
        }
    }

    /// The code of an operation whose archive the service refused.
    pub(crate) const fn delivery_failed(self) -> &'static str {
        match self {
            Self::AiArchive => "platform.ai_archive.delivery_failed",
            Self::SocialExport => "platform.social_export.delivery_failed",
        }
    }

    /// The largest archive, in bytes.
    pub(crate) fn ceiling(self, state: &ApiState) -> u64 {
        match self {
            Self::AiArchive => state.archive_max_bytes,
            Self::SocialExport => state
                .archive_max_bytes
                .min(data_export_receipt::MAX_ARCHIVE_BYTES),
        }
    }

    /// The receipt route, when it is not the one that the route of the service configures.
    pub(crate) const fn receipt_path(self) -> Option<&'static str> {
        match self {
            Self::AiArchive => None,
            Self::SocialExport => Some(data_export_receipt::RECEIPT_PATH),
        }
    }

    /// Whether `document` says that `provider` takes archives of this family.
    pub(crate) fn is_receiver(self, document: &serde_json::Value, provider: &str) -> bool {
        match self {
            Self::AiArchive => platform_receipt::is_receipt_capability_document(document, provider),
            Self::SocialExport => {
                data_export_receipt::is_receipt_capability_document(document, provider)
            }
        }
    }

    /// The owner of what this caller sends, or the refusal of a caller that sends none.
    ///
    /// The two answers differ on purpose. A caller that may not send an AI archive learns nothing
    /// about them. The user of a Data Export may see that this session cannot send one.
    pub(crate) async fn owner(
        self,
        state: &ApiState,
        principal: Principal,
    ) -> Result<Owner, FailureKind> {
        let kind = match principal.device_id {
            Some(device_id) if principal.kind == SessionKind::Device => {
                active_device(state, principal.user_id, device_id).await
            }
            _ => None,
        };
        let user_id = principal.user_id;
        match self {
            Self::AiArchive if principal.kind == SessionKind::Browser => Ok(Owner {
                user_id,
                device_id: None,
            }),
            Self::AiArchive if kind == Some(DeviceKind::ExportAgent) => Ok(Owner {
                user_id,
                device_id: principal.device_id,
            }),
            Self::AiArchive => Err(FailureKind::NotFound),
            Self::SocialExport
                if principal.kind == SessionKind::Browser
                    || matches!(
                        kind,
                        Some(DeviceKind::Mobile | DeviceKind::BrowserExtension)
                    ) =>
            {
                Ok(Owner {
                    user_id,
                    device_id: None,
                })
            }
            Self::SocialExport => Err(FailureKind::Forbidden),
        }
    }

    pub(crate) const fn not_ready(self) -> FailureKind {
        match self {
            Self::AiArchive => FailureKind::NotFound,
            Self::SocialExport => FailureKind::UpstreamUnavailable,
        }
    }

    pub(crate) const fn too_large(self) -> FailureKind {
        match self {
            Self::AiArchive => FailureKind::PayloadTooLarge,
            Self::SocialExport => FailureKind::SocialExportTooLarge,
        }
    }

    pub(crate) const fn storage_full(self) -> FailureKind {
        match self {
            Self::AiArchive => FailureKind::ArchiveStorageFull,
            Self::SocialExport => FailureKind::SocialExportStorageFull,
        }
    }

    pub(crate) const fn finalize_running(self) -> FailureKind {
        match self {
            Self::AiArchive => FailureKind::ArchiveFinalizeRunning,
            Self::SocialExport => FailureKind::SocialExportFinalizeRunning,
        }
    }

    pub(crate) const fn cancelled(self) -> FailureKind {
        match self {
            Self::AiArchive => FailureKind::ArchiveCancelled,
            Self::SocialExport => FailureKind::SocialExportCancelled,
        }
    }

    pub(crate) const fn ended(self) -> FailureKind {
        match self {
            Self::AiArchive => FailureKind::ArchiveEnded,
            Self::SocialExport => FailureKind::SocialExportEnded,
        }
    }
}

/// The kind of an active device of `user_id`.
async fn active_device(state: &ApiState, user_id: Uuid, device_id: Uuid) -> Option<DeviceKind> {
    platform_identity::device::find_device(state.database.pool(), device_id)
        .await
        .ok()
        .flatten()
        .filter(|device| device.user_id == user_id && device.is_active())
        .map(|device| device.kind)
}
