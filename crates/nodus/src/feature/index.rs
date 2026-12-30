//! The bit index of each capability.

use super::Feature;

impl Feature {
    /// Position in declaration order, used as the bit index in [`ActiveFeatures`].
    ///
    /// An exhaustive match rather than `self as usize`: a new variant must be given a
    /// slot explicitly, and it cannot silently alias an existing feature's bit.
    ///
    /// [`ActiveFeatures`]: crate::ActiveFeatures
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Admin => 0,
            Self::Moderation => 1,
            Self::Scanners => 2,
            Self::Topology => 3,
            Self::Protocol => 4,
            Self::RemoteBlocks => 5,
            Self::Polls => 6,
            Self::Batch => 7,
            Self::Appeals => 8,
            Self::InstanceRules => 9,
            Self::ModerationRules => 10,
            Self::MediaQuarantine => 11,
            Self::BlockLists => 12,
            Self::ModerationStats => 13,
            Self::RemoteAccounts => 14,
            Self::Warnings => 15,
            Self::Escalation => 16,
            Self::FederationDelivery => 17,
            Self::DomainPauses => 18,
            Self::SettingsTransfer => 19,
            Self::ReportForwarding => 20,
            Self::AccountDeletion => 21,
            Self::Favourites => 22,
            Self::Bookmarks => 23,
            Self::Conversations => 24,
            Self::Lists => 25,
            Self::Filters => 26,
            Self::ScheduledStatuses => 27,
            Self::Notifications => 28,
            Self::Announcements => 29,
            Self::Search => 30,
            Self::Directory => 31,
            Self::Markers => 32,
            Self::Preferences => 33,
            Self::Streaming => 34,
            Self::Tags => 35,
            Self::AdminOverview => 36,
            Self::AdminAnnouncements => 37,
            Self::AdminAudit => 38,
            Self::AdminDomains => 39,
            Self::AdminEmail => 40,
            Self::AdminEscalation => 41,
            Self::AdminFederation => 42,
            Self::AdminProtocol => 43,
            Self::AdminReplies => 44,
            Self::AdminRules => 45,
            Self::AdminScanners => 46,
            Self::AdminSettings => 47,
            Self::AdminTopology => 48,
            Self::ModerationAccounts => 49,
            Self::ModerationAppeals => 50,
            Self::ModerationFederation => 51,
            Self::ModerationFlags => 52,
            Self::ModerationMedia => 53,
            Self::ModerationRegistrations => 54,
            Self::ModerationReports => 55,
            Self::Mutes => 56,
            Self::Blocks => 57,
            Self::DomainBlocks => 58,
            Self::Sessions => 59,
            Self::TwoFactor => 60,
            Self::Exports => 61,
            Self::FeaturedTags => 62,
            Self::NotificationSettings => 63,
            Self::Pages => 64,
            Self::StylePublic => 65,
            Self::Push => 66,
            Self::MediaLibrary => 67,
            Self::Libraries => 68,
            Self::LibraryProgress => 69,
            Self::Groups => 70,
            Self::Attendance => 71,
        }
    }
}
