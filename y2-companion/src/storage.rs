//! Canonical storage paths and schema constants for Y2Allen.

/// Current `Y2DATA` (`/data`) schema version managed by `y2-companion`.
pub const DATA_SCHEMA_VERSION: u32 = 1;

/// Persistent user data partition mount point (preserved across `Y2ROOT` OTAs).
pub const DATA_ROOT: &str = "/data";

/// External microSD mount point (`ext4`).
pub const SD_ROOT: &str = "/media/sd";

/// Navidrome-managed music library tree.
pub const SD_MUSIC_DIR: &str = "/media/sd/Music";

/// Day-1 open and unlocked gift tracks.
pub const SD_GIFT_DIR: &str = "/media/sd/Gift";

/// Audiobookshelf-managed podcasts tree (v1.1+).
pub const SD_PODCASTS_DIR: &str = "/media/sd/Podcasts";

/// Hidden, scanner-excluded & MTP-excluded locked gift vault.
pub const SD_GIFT_VAULT_DIR: &str = "/media/sd/.gift_vault";

/// Hidden, scanner-excluded & MTP-excluded atomic download staging directory.
pub const SD_STAGING_DIR: &str = "/media/sd/.staging";

/// Default local HTTP port for SSH key pairing and unified Home Lab Setup.
pub const SETUP_SERVER_PORT: u16 = 8421;
