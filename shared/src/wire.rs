//! JSON bodies of the Waypoint API (`/v1`). Unknown fields are rejected on requests, so a
//! typo or a probing client gets a clear 400 instead of being ignored.
//!
//! Binary values (keys, signatures, challenges) travel as unpadded base64url strings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::rules::Role;

pub const API_PREFIX: &str = "/v1";
/// Signed text for a login: `LOGIN_CONTEXT + challenge`. Binds a signature to this use.
pub const LOGIN_CONTEXT: &str = "vrcwaypoint-login-v1\n";

// ---------- bootstrap ----------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bootstrap {
    pub server_version: String,
    pub api: u32,
    /// Apps older than this should ask the user to update (dev updater handles it).
    pub min_app_version: String,
    pub maintenance: bool,
    /// Seconds between sync calls while the window is open.
    pub poll_secs: u32,
    /// Seconds between sync calls while only the tray is shown.
    pub poll_secs_idle: u32,
}

// ---------- auth ----------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChallengeResp {
    pub challenge: String,
    pub expires_in: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LoginReq {
    /// Ed25519 public key, 32 bytes.
    pub pubkey: String,
    pub challenge: String,
    /// Signature over `LOGIN_CONTEXT + challenge`.
    pub signature: String,
    /// The VRChat account this app is logged in to. A claim: the server cannot check it.
    pub usr_id: String,
    pub display_name: String,
    /// Proof of a Discord login, needed the first time (and on a new PC). See `DiscordProof`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord: Option<DiscordProof>,
}

/// The one-time code the loopback redirect delivered, plus the PKCE verifier it was bound to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiscordProof {
    pub code: String,
    pub verifier: String,
}

/// Error code of a login or request that needs the Discord account linked first.
pub const ERR_DISCORD_REQUIRED: &str = "discord_required";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountView {
    pub id: String,
    pub usr_id: String,
    pub display_name: String,
    /// Always false: VRChat names and ids are claims the server can't check.
    pub verified: bool,
    /// The linked Discord account's name (the account is identified by its Discord id).
    #[serde(default)]
    pub discord_name: String,
    /// Short fingerprint of the account key (so a developer can be allow-listed).
    pub key_fingerprint: String,
    /// May create global hubs.
    pub developer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionResp {
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub account: AccountView,
}

// ---------- hubs ----------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HubKind {
    Hub,
    /// Open to every Waypoint user, created by developers only. No member list, only counts.
    Global,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HubView {
    pub id: String,
    pub name: String,
    pub kind: HubKind,
    /// A full VRChat location (`wrld_…:name~tags`). Untrusted: the app re-validates it.
    pub location: String,
    /// Bumps on every change to the hub or its members.
    pub rev: i64,
    pub owner_id: String,
    /// My role in it.
    pub role: Role,
    pub member_count: u32,
    pub updated_at: i64,
    /// Global hubs: people per instance before the next one opens. 0 for normal hubs.
    #[serde(default)]
    pub per_instance: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemberView {
    pub account_id: String,
    pub usr_id: String,
    pub display_name: String,
    pub role: Role,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HubFull {
    #[serde(flatten)]
    pub hub: HubView,
    /// Empty for global hubs.
    pub members: Vec<MemberView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HubCreate {
    pub name: String,
    pub location: String,
    /// Only developers may ask for `global`.
    #[serde(default = "default_kind")]
    pub kind: HubKind,
    /// Global hubs only: people per instance (see `rules::clean_per_instance`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_instance: Option<u32>,
}

fn default_kind() -> HubKind {
    HubKind::Hub
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HubUpdate {
    /// The `rev` this edit is based on. A different current rev answers 409.
    pub rev: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    /// Global hubs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_instance: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoleReq {
    pub role: Role,
}

// ---------- instances of a global hub ----------
//
// A global hub is one place with as many instances as it needs: number 1 is `location`, number n
// is `Instance::numbered(n)`. The server says which number people go to next, so everyone who
// arrives fills the same one. It never sees VRChat itself: the app checks the instance with the
// player's own login and asks again when it is full or closed.

/// `POST /v1/hubs/{id}/place`: keep a place for me.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlaceReq {
    /// Instance numbers VRChat says are full.
    #[serde(default)]
    pub full: Vec<u32>,
    /// Instance numbers VRChat says are closed for good.
    #[serde(default)]
    pub closed: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaceResp {
    pub number: u32,
    /// The hub's current place (number 1). Untrusted: the app validates it.
    pub location: String,
    pub per_instance: u32,
}

/// Where a global hub stands right now, in every sync answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GlobalPlace {
    /// The instance I would go to now (mine, if I am in one). Nothing is reserved.
    pub number: u32,
    /// Waypoint users inside, over all instances.
    pub here: u32,
    /// Instances with somebody inside.
    pub instances: u32,
}

// ---------- invites ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InviteCreate {
    #[serde(default)]
    pub ttl_secs: Option<u32>,
    #[serde(default)]
    pub max_uses: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InviteView {
    pub id: String,
    /// Only present in the answer to creating it: the server keeps only a hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub expires_at: i64,
    pub max_uses: u32,
    pub uses: u32,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct JoinReq {
    pub code: String,
}

/// What the public landing page and the join confirmation dialog show: nothing secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InvitePreview {
    pub hub_name: String,
    pub member_count: u32,
    pub owner_name: String,
}

// ---------- sync + presence ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceState {
    /// the Waypoint app is open
    Launcher,
    /// VRChat is running
    InGame,
    /// in the hub's home instance (reported per hub)
    Home,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SyncReq {
    /// `rev` of each hub the app already has, so only changed hubs come back.
    #[serde(default)]
    pub known: BTreeMap<String, i64>,
    pub state: PresenceState,
    /// Hubs whose home instance I am in right now (only meaningful with `in_game`/`home`).
    #[serde(default)]
    pub home_in: Vec<String>,
    /// Global hub id -> number of its instance I am in. Older servers refuse this field: send it
    /// only to one that answered with `places`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inside: BTreeMap<String, u32>,
    /// Show me as offline to everyone.
    #[serde(default)]
    pub appear_offline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterEntry {
    pub account_id: String,
    pub state: PresenceState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncResp {
    pub server_time: i64,
    /// Hubs that are new or changed.
    pub hubs: Vec<HubFull>,
    /// Hub ids I am no longer in (left, kicked or deleted).
    pub removed: Vec<String>,
    /// Who is around, per hub id. Online members only; missing = offline. Global hubs: empty.
    pub roster: BTreeMap<String, Vec<RosterEntry>>,
    /// Online count per global hub id.
    pub global_online: BTreeMap<String, u32>,
    /// Per global hub id (newer servers only).
    #[serde(default)]
    pub places: BTreeMap<String, GlobalPlace>,
    /// When `places` and `global_online` were counted, server time (0: a server that doesn't say).
    /// The newer of this and a pushed [`LiveMsg::Counts`] is right.
    #[serde(default)]
    pub counted_at: i64,
    /// The server pushes changes over `GET /v1/live` (newer servers only).
    #[serde(default)]
    pub live: bool,
    pub poll_secs: u32,
    /// Seconds between syncs while the app sits in the tray (newer servers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_secs_idle: Option<u32>,
    /// Announcements that are running now (newest first, at most `MAX_ANNOUNCEMENTS_SHOWN`).
    #[serde(default)]
    pub announcements: Vec<Announcement>,
}

// ---------- push ----------

/// People in one global hub.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GlobalCount {
    /// Waypoint users in it, over all instances.
    pub here: u32,
    /// Instances with somebody in them.
    pub instances: u32,
}

/// What the server sends over the WebSocket. Apps ignore a kind they don't know. The app sends
/// nothing back.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveMsg {
    /// The global hubs were counted again.
    Counts {
        /// Server time of the count, see [`SyncResp::counted_at`].
        at: i64,
        /// Waypoint users online.
        online: u32,
        /// By global hub id; a missing hub is empty.
        hubs: BTreeMap<String, GlobalCount>,
    },
    /// A member of a hub came, went or changed state. `None` = offline.
    Presence {
        hub_id: String,
        account_id: String,
        state: Option<PresenceState>,
    },
    /// Something else changed (a hub, its members, an announcement): sync now.
    Sync,
}

// ---------- announcements and admin ----------

pub const MAX_ANNOUNCEMENTS_SHOWN: usize = 3;
pub const ANNOUNCE_TITLE_MAX: usize = 80;
pub const ANNOUNCE_BODY_MAX: usize = 400;
pub const ANNOUNCE_LINK_MAX: usize = 200;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AnnounceLevel {
    #[default]
    Info,
    Warning,
    /// Cannot be dismissed.
    Critical,
}

impl AnnounceLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            AnnounceLevel::Info => "info",
            AnnounceLevel::Warning => "warning",
            AnnounceLevel::Critical => "critical",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "info" => Some(AnnounceLevel::Info),
            "warning" => Some(AnnounceLevel::Warning),
            "critical" => Some(AnnounceLevel::Critical),
            _ => None,
        }
    }
}

/// A message every Waypoint user sees on Home. Plain text only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Announcement {
    pub id: String,
    pub level: AnnounceLevel,
    pub title: String,
    pub body: String,
    /// Optional `https://` link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub starts_at: i64,
    pub ends_at: i64,
}

impl Announcement {
    pub fn dismissible(&self) -> bool {
        self.level != AnnounceLevel::Critical
    }
}

/// Developers only: publish an announcement that starts now and runs for `hours`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AnnounceCreate {
    pub level: AnnounceLevel,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub link: Option<String>,
    pub hours: u32,
}

/// Longest announcement, in hours (30 days).
pub const ANNOUNCE_MAX_HOURS: u32 = 720;

impl AnnounceCreate {
    /// Check lengths, the link and the duration; returns a short reason on failure. The text
    /// is trimmed by the caller before it is stored.
    pub fn check(&self) -> Result<(), &'static str> {
        let plain = |t: &str| !t.chars().any(|c| c.is_control() && c != '\n');
        let title = self.title.trim();
        if title.is_empty() || title.chars().count() > ANNOUNCE_TITLE_MAX || !plain(title) {
            return Err("The title must be 1 to 80 characters.");
        }
        let body = self.body.trim();
        if body.chars().count() > ANNOUNCE_BODY_MAX || !plain(body) {
            return Err("The message can be at most 400 characters.");
        }
        if let Some(l) = self
            .link
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            if !l.starts_with("https://")
                || l.len() > ANNOUNCE_LINK_MAX
                || l.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err("The link must start with https://.");
            }
        }
        if self.hours == 0 || self.hours > ANNOUNCE_MAX_HOURS {
            return Err("An announcement runs for 1 to 720 hours.");
        }
        Ok(())
    }
}

/// Developers only: how many people use Waypoint. Counts only, no names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AdminStats {
    /// Synced in the last few minutes.
    pub online: i64,
    /// Of those, with VRChat running.
    pub in_game: i64,
    /// Seen in the last 24 hours.
    pub day: i64,
    /// Seen in the last 30 days.
    pub month: i64,
    pub accounts: i64,
    pub hubs: i64,
    pub announcements: Vec<Announcement>,
    // The fields below came later; `default` keeps an older Worker's answer readable.
    /// Accounts created in the last 24 hours / 7 days.
    #[serde(default)]
    pub new_day: i64,
    #[serde(default)]
    pub new_week: i64,
    /// Online now and inside a hub's home instance.
    #[serde(default)]
    pub home: i64,
    /// Online now with the "appear offline" switch on.
    #[serde(default)]
    pub hidden: i64,
    /// Hubs that are global (made by developers).
    #[serde(default)]
    pub hubs_global: i64,
    /// All hub memberships, and invites that can still be used.
    #[serde(default)]
    pub memberships: i64,
    #[serde(default)]
    pub invites_active: i64,
    /// Sign-ins that have not expired yet.
    #[serde(default)]
    pub sessions: i64,
    /// New accounts per UTC day, last 14 days, oldest first (today last).
    #[serde(default)]
    pub signups_14d: Vec<i64>,
    /// Highest online count per UTC day, last 14 days.
    #[serde(default)]
    pub peak_14d: Vec<i64>,
    /// Highest online count per hour, last 24 hours, oldest first.
    #[serde(default)]
    pub online_24h: Vec<i64>,
    /// Average database check time (ms) per hour, last 24 hours; 0 = no check that hour.
    #[serde(default)]
    pub latency_24h: Vec<i64>,
    /// Database checks in the last 24 hours: how many worked, how many were expected.
    #[serde(default)]
    pub checks_ok_24h: i64,
    #[serde(default)]
    pub checks_expected_24h: i64,
    /// Slowest check in the last 24 hours (ms).
    #[serde(default)]
    pub ms_max_24h: i64,
    #[serde(default)]
    pub server_version: String,
    #[serde(default)]
    pub health: Option<crate::status::ServerStatus>,
}

// ---------- errors ----------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorBody {
    /// Stable machine code, e.g. `rev_conflict`, `hub_limit`, `bad_code`.
    pub error: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_fields_are_rejected() {
        let r: Result<JoinReq, _> = serde_json::from_str(r#"{"code":"A","x":1}"#);
        assert!(r.is_err());
        let r: Result<HubUpdate, _> = serde_json::from_str(r#"{"rev":1,"admin":true}"#);
        assert!(r.is_err());
    }

    #[test]
    fn announcement_checks() {
        let ok = AnnounceCreate {
            level: AnnounceLevel::Info,
            title: "Maintenance tonight".into(),
            body: String::new(),
            link: Some("https://vrchat.rezzyowo.net/".into()),
            hours: 24,
        };
        assert!(ok.check().is_ok());
        let mut bad = ok.clone();
        bad.link = Some("javascript:alert(1)".into());
        assert!(bad.check().is_err());
        bad = ok.clone();
        bad.title = "  ".into();
        assert!(bad.check().is_err());
        bad = ok.clone();
        bad.hours = 0;
        assert!(bad.check().is_err());
        bad = ok.clone();
        bad.body = "x".repeat(401);
        assert!(bad.check().is_err());
        let critical = Announcement {
            id: "a".into(),
            level: AnnounceLevel::Critical,
            title: "t".into(),
            body: String::new(),
            link: None,
            starts_at: 0,
            ends_at: 1,
        };
        assert!(!critical.dismissible());
    }

    #[test]
    fn hub_full_flattens() {
        let v = HubFull {
            hub: HubView {
                id: "h".into(),
                name: "n".into(),
                kind: HubKind::Hub,
                location: "l".into(),
                rev: 3,
                owner_id: "o".into(),
                role: Role::Admin,
                member_count: 2,
                updated_at: 9,
                per_instance: 0,
            },
            members: vec![],
        };
        let s = serde_json::to_string(&v).unwrap();
        assert!(s.contains(r#""role":"admin""#) && s.contains(r#""kind":"hub""#));
        assert!(!s.contains("\"hub\":"));
        assert_eq!(serde_json::from_str::<HubFull>(&s).unwrap(), v);
    }

    #[test]
    fn create_defaults_to_normal_hub() {
        let c: HubCreate = serde_json::from_str(r#"{"name":"a","location":"b"}"#).unwrap();
        assert_eq!(c.kind, HubKind::Hub);
    }
}
