//! The closed vocabulary of public capabilities.
//!
//! `ARCHITECTURE.md` S12: "Capabilities reflect enabled, healthy, and authorized features. They do
//! not reveal internal service topology or secrets." S19 invariant 12: they describe supported
//! public behaviour, not topology.
//!
//! ADR-0008 fixes what that means. A capability is a variant of this enum, it names a route family
//! this build actually serves, and it is reported when its deployment requirement is configured,
//! the components that requirement names are healthy, and the caller is authorized for it.
//!
//! S12 prints six example names. Five of them describe features Platform serves no route for, so
//! they are deliberately absent: a name on this list is a promise the route tree has to keep.

/// A public capability, and the whole vocabulary of them.
///
/// An enum rather than a string so the set is closed at compile time: the response body is drawn
/// from a fixed collection of literals and can never carry an operator-supplied value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Capability {
    /// `ai_archives.chatgpt` — uploading the export of this provider, starting at
    /// `POST /v1/ai-archives/{provider}`. Only a caller that may upload one sees the name.
    AiArchivesChatgpt,
    /// `ai_archives.claude` — the same for Claude.
    AiArchivesClaude,
    /// `channel_digests.manage` — subscribing to channels, asking for a digest and reading it,
    /// starting at `GET /v1/channel-digests/subscriptions`.
    ChannelDigestsManage,
    /// `content.submit` — submitting an address for capture, at `POST /v1/captures`.
    ContentSubmit,
    /// `content.submit_file` — sending a file for capture, starting at `POST /v1/captures/files`.
    ContentSubmitFile,
    /// `feeds.manage` — subscribing to RSS and Atom feeds, starting at `POST /v1/feeds`.
    FeedsManage,
    /// `library.ask` — asking the caller-owned library a question.
    LibraryAsk,
    /// `library.read_state` — replacing one caller-owned analysis read state.
    LibraryReadState,
    /// `library.search` — searching or browsing the caller-owned library.
    LibrarySearch,
    /// `notes.vaults` — connecting and reading Obsidian vaults through the notes route, starting at
    /// `POST /v1/notes/connections`.
    NotesVaults,
    /// `sessions.passkeys` — adding passkeys, at `POST /v1/passkeys/registrations`, and signing in
    /// with one.
    SessionsPasskeys,
    /// `sites.manage` — managing the owner's sites through the sites route, starting at
    /// `GET /v1/sites`.
    SitesManage,
    /// `social_exports.instagram` — uploading the Data Export of Instagram, starting at
    /// `POST /v1/social-exports/{provider}`.
    SocialExportsInstagram,
    /// `social_exports.threads` — the same for Threads.
    SocialExportsThreads,
    /// `telegram.mini_app` — exchanging a `ratatoskr-telegram` identity assertion for a session, at
    /// `POST /v1/sessions/telegram`.
    TelegramMiniApp,
}

impl Capability {
    /// Every capability, in wire order — sorted, so two consecutive responses from an unchanged
    /// deployment are byte-identical. The array length is the documented count, so adding a variant
    /// without extending this does not compile.
    pub const ALL: [Self; 15] = [
        Self::AiArchivesChatgpt,
        Self::AiArchivesClaude,
        Self::ChannelDigestsManage,
        Self::ContentSubmit,
        Self::ContentSubmitFile,
        Self::FeedsManage,
        Self::LibraryAsk,
        Self::LibraryReadState,
        Self::LibrarySearch,
        Self::NotesVaults,
        Self::SessionsPasskeys,
        Self::SitesManage,
        Self::SocialExportsInstagram,
        Self::SocialExportsThreads,
        Self::TelegramMiniApp,
    ];

    /// The public name. This is a contract: a client gates a feature on this exact string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AiArchivesChatgpt => "ai_archives.chatgpt",
            Self::AiArchivesClaude => "ai_archives.claude",
            Self::ChannelDigestsManage => "channel_digests.manage",
            Self::ContentSubmit => "content.submit",
            Self::ContentSubmitFile => "content.submit_file",
            Self::FeedsManage => "feeds.manage",
            Self::LibraryAsk => "library.ask",
            Self::LibraryReadState => "library.read_state",
            Self::LibrarySearch => "library.search",
            Self::NotesVaults => "notes.vaults",
            Self::SessionsPasskeys => "sessions.passkeys",
            Self::SitesManage => "sites.manage",
            Self::SocialExportsInstagram => "social_exports.instagram",
            Self::SocialExportsThreads => "social_exports.threads",
            Self::TelegramMiniApp => "telegram.mini_app",
        }
    }

    /// What this deployment must have configured and healthy for the capability to work end to end
    /// from the caller's side.
    #[must_use]
    pub const fn requires(self) -> Requirement {
        match self {
            // The whole path: staging, the last probe of the importer, and the reports that end it.
            Self::AiArchivesChatgpt => Requirement::DatabaseAndChatgptArchives,
            Self::AiArchivesClaude => Requirement::DatabaseAndClaudeArchives,
            // The commands need the bus, for the reason below, and the reads need the service. The
            // name follows its API alone: a lost Telegram session stops its worker, not these routes.
            Self::ChannelDigestsManage => Requirement::DatabaseBusAndChannelDigests,
            // Not only the database. A capture is accepted durably with no bus configured — the
            // outbox is the durable half — but the command is then never published and the
            // operation never progresses. From the client's side that is not a working feature.
            Self::ContentSubmit => Requirement::DatabaseAndBus,
            Self::ContentSubmitFile => Requirement::DatabaseBusAndFileRoot,
            // The bus takes the captures, and the extractor reads the feeds (ADR-0020).
            Self::FeedsManage => Requirement::DatabaseBusAndFeedReader,
            // Knowledge says whether it takes questions: they need a model, and they can be off.
            Self::LibraryAsk => Requirement::DatabaseAndLibraryQuestions,
            Self::LibraryReadState | Self::LibrarySearch => Requirement::DatabaseAndKnowledge,
            // Not a sample of notes: the notes service serves no capability document. The route
            // is what Edge needs to serve the connect and every other notes path.
            Self::NotesVaults => Requirement::DatabaseAndNotesRoute,
            // The relying party id is what an authenticator binds a passkey to (ADR-0019).
            Self::SessionsPasskeys => Requirement::DatabaseAndPasskeys,
            // The same rule for the sites route: the name follows the route that Edge needs to
            // serve `/v1/sites` and every route under it.
            Self::SitesManage => Requirement::DatabaseAndSitesRoute,
            // The whole path: staging, the last probe of the service, and the reports that end it.
            Self::SocialExportsInstagram => Requirement::DatabaseAndInstagramExports,
            Self::SocialExportsThreads => Requirement::DatabaseAndThreadsExports,
            // No bus: exchanging an assertion for a session touches the database and nothing else.
            // The key is what makes it possible at all — without one, Platform cannot verify what
            // `ratatoskr-telegram` says and the route refuses everything (ADR-0011).
            Self::TelegramMiniApp => Requirement::DatabaseAndAssertionKey,
        }
    }
}

impl core::fmt::Display for Capability {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a capability needs from the deployment it runs in.
///
/// Two variants, because two are what the vocabulary distinguishes today. A third arrives with the
/// first capability that needs something else, not before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Requirement {
    /// A reachable database.
    Database,
    /// A reachable database and a configured bus.
    DatabaseAndBus,
    /// A reachable database, a configured bus and a configured root for captured files.
    DatabaseBusAndFileRoot,
    /// A reachable database, a configured bus and a healthy last probe of the digest service.
    DatabaseBusAndChannelDigests,
    /// A reachable database, a configured bus and a healthy last probe of the feed reader.
    DatabaseBusAndFeedReader,
    /// A reachable database and a configured assertion key.
    DatabaseAndAssertionKey,
    /// A reachable database and a healthy last background observation of Knowledge.
    DatabaseAndKnowledge,
    /// A reachable database and a Knowledge that takes questions by its last observation.
    DatabaseAndLibraryQuestions,
    /// A reachable database and a configured notes route.
    DatabaseAndNotesRoute,
    /// A reachable database and a configured relying party id.
    DatabaseAndPasskeys,
    /// A reachable database and a configured sites route.
    DatabaseAndSitesRoute,
    /// A reachable database and a healthy path for the archives of the first AI provider.
    DatabaseAndChatgptArchives,
    /// A reachable database and a healthy path for the archives of Claude.
    DatabaseAndClaudeArchives,
    /// A reachable database and a healthy path for the Data Exports of Instagram.
    DatabaseAndInstagramExports,
    /// A reachable database and a healthy path for the Data Exports of Threads.
    DatabaseAndThreadsExports,
}

impl Requirement {
    /// Whether this requirement is met by `deployment`.
    #[must_use]
    pub const fn is_met(self, deployment: &Deployment) -> bool {
        match self {
            Self::Database => deployment.database_reachable,
            Self::DatabaseAndBus => deployment.database_reachable && deployment.bus_configured,
            Self::DatabaseBusAndFileRoot => {
                deployment.database_reachable
                    && deployment.bus_configured
                    && deployment.file_root_configured
            }
            Self::DatabaseBusAndChannelDigests => {
                deployment.database_reachable
                    && deployment.bus_configured
                    && matches!(
                        deployment.channel_digests,
                        DependencyAvailability::Available
                    )
            }
            Self::DatabaseBusAndFeedReader => {
                deployment.database_reachable
                    && deployment.bus_configured
                    && matches!(deployment.feed_reader, DependencyAvailability::Available)
            }
            Self::DatabaseAndAssertionKey => {
                deployment.database_reachable && deployment.assertion_key_configured
            }
            Self::DatabaseAndKnowledge => {
                deployment.database_reachable
                    && matches!(deployment.knowledge, DependencyAvailability::Available)
            }
            Self::DatabaseAndLibraryQuestions => {
                deployment.database_reachable
                    && matches!(
                        deployment.library_questions,
                        DependencyAvailability::Available
                    )
            }
            Self::DatabaseAndNotesRoute => {
                deployment.database_reachable && deployment.notes_route_configured
            }
            Self::DatabaseAndPasskeys => {
                deployment.database_reachable && deployment.passkeys_configured
            }
            Self::DatabaseAndSitesRoute => {
                deployment.database_reachable && deployment.sites_route_configured
            }
            Self::DatabaseAndChatgptArchives => {
                deployment.database_reachable && deployment.chatgpt_archives_ready
            }
            Self::DatabaseAndClaudeArchives => {
                deployment.database_reachable && deployment.claude_archives_ready
            }
            Self::DatabaseAndInstagramExports => {
                deployment.database_reachable && deployment.instagram_exports_ready
            }
            Self::DatabaseAndThreadsExports => {
                deployment.database_reachable && deployment.threads_exports_ready
            }
        }
    }
}

/// Last-observed availability of a synchronous domain dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DependencyAvailability {
    /// No successful observation exists, or the latest observation failed.
    #[default]
    Unavailable,
    /// The latest background observation succeeded.
    Available,
}

/// What this deployment has, as far as a capability is concerned.
///
/// A struct rather than a growing argument list, because every capability added since has needed a
/// different subset and a positional `bool` pair was already one rename away from being silently
/// swapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one independent fact that a capability requirement reads"
)]
pub struct Deployment {
    /// What the readiness prober last found — never a fresh probe. A public request must not be the
    /// thing that opens a connection in order to decide whether connections can be opened.
    pub database_reachable: bool,
    /// Whether an event bus is configured at all. Not "is the broker up": a bus that is configured
    /// and briefly unreachable still publishes the outbox when it returns, whereas a deployment
    /// with none never will.
    pub bus_configured: bool,
    /// Whether a root for captured files is configured.
    pub file_root_configured: bool,
    /// Whether an assertion verification key is configured.
    pub assertion_key_configured: bool,
    /// The last background probe of the digest service, unavailable where none is configured.
    pub channel_digests: DependencyAvailability,
    /// The last background probe of the feed reader, unavailable where none is configured.
    pub feed_reader: DependencyAvailability,
    /// The last background Knowledge capability observation.
    pub knowledge: DependencyAvailability,
    /// Whether the last observation of Knowledge said that it takes questions.
    pub library_questions: DependencyAvailability,
    /// Whether the gateway routes the notes service.
    pub notes_route_configured: bool,
    /// Whether a relying party id is configured.
    pub passkeys_configured: bool,
    /// Whether the gateway routes the sites service.
    pub sites_route_configured: bool,
    /// Whether an archive of `chatgpt` can be staged, delivered and reported.
    pub chatgpt_archives_ready: bool,
    /// The same for `claude`.
    pub claude_archives_ready: bool,
    /// Whether a Data Export of Instagram can be staged, delivered and reported.
    pub instagram_exports_ready: bool,
    /// The same for Threads.
    pub threads_exports_ready: bool,
}
