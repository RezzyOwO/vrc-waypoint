//! Roles, limits and input validation. The server enforces these; the app uses the same
//! functions only to grey out what would be refused.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::instance::is_uuid;

/// Hubs one account may create.
pub const MAX_OWNED_HUBS: u32 = 3;
/// Normal hubs one account may be a member of, owned ones included.
pub const MAX_JOINED_HUBS: u32 = 10;
pub const MAX_MEMBERS_PER_HUB: u32 = 80;
pub const MAX_INVITES_PER_HUB_PER_DAY: u32 = 20;
pub const MAX_ACTIVE_INVITES_PER_HUB: u32 = 20;
pub const MAX_NAME_CHARS: usize = 40;
pub const MAX_DISPLAY_NAME_CHARS: usize = 64;
/// Invite defaults and bounds, in seconds / uses.
pub const INVITE_DEFAULT_TTL_SECS: u32 = 7 * 24 * 3600;
pub const INVITE_MAX_TTL_SECS: u32 = 30 * 24 * 3600;
pub const INVITE_DEFAULT_USES: u32 = 10;
pub const INVITE_MAX_USES: u32 = 80;

/// Hubs open to everyone, all developers together.
pub const MAX_GLOBAL_HUBS: u32 = 5;
/// Instances one global hub can spread over.
pub const MAX_INSTANCES: u32 = 50;
/// People per instance of a global hub when nobody chose a number.
pub const DEFAULT_PER_INSTANCE: u32 = 40;
/// So many different accounts must say that an instance is closed before the server skips it for
/// everyone. (Each app skips it for its own player at once.)
pub const CLOSED_REPORTS: u32 = 3;

/// People per instance: 1 to 80, VRChat's largest instance.
pub fn clean_per_instance(n: u32) -> Option<u32> {
    (1..=80).contains(&n).then_some(n)
}

/// Which instance somebody goes to: the one they are in (or have a place in), else the lowest
/// number with room, so people fill one instance before the next one opens and gaps close again.
/// `taken`: people per instance, without this person. `shut`: closed for everyone. `avoid`: full
/// or closed as far as this person's app can see. `None`: no instance is left.
pub fn pick_instance(
    per_instance: u32,
    taken: &BTreeMap<u32, u32>,
    shut: &[u32],
    mine: Option<u32>,
    avoid: &[u32],
) -> Option<u32> {
    let ok = |n: &u32| (1..=MAX_INSTANCES).contains(n) && !avoid.contains(n);
    mine.filter(ok).or_else(|| {
        (1..=MAX_INSTANCES)
            .filter(ok)
            .filter(|n| !shut.contains(n))
            .find(|n| taken.get(n).copied().unwrap_or(0) < per_instance)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Member,
    Admin,
    Owner,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Member => "member",
            Role::Admin => "admin",
            Role::Owner => "owner",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "member" => Some(Role::Member),
            "admin" => Some(Role::Admin),
            "owner" => Some(Role::Owner),
            _ => None,
        }
    }
    /// Change name or instance.
    pub fn can_edit(self) -> bool {
        self >= Role::Admin
    }
    pub fn can_invite(self) -> bool {
        self >= Role::Admin
    }
    /// Admins may remove members, not other admins or the owner; the owner may remove anyone else.
    pub fn can_kick(self, target: Role) -> bool {
        match self {
            Role::Owner => target != Role::Owner,
            Role::Admin => target == Role::Member,
            Role::Member => false,
        }
    }
    /// Only the owner promotes and demotes, and only between member and admin.
    pub fn can_set_role(self, to: Role) -> bool {
        self == Role::Owner && to != Role::Owner
    }
    pub fn can_delete_hub(self) -> bool {
        self == Role::Owner
    }
}

fn clean(s: &str, max_chars: usize) -> Option<String> {
    let shown: String = s.chars().filter(|c| !is_hidden(*c)).collect();
    let t = shown.trim();
    let n = t.chars().count();
    if n == 0 || n > max_chars || t.chars().any(char::is_control) {
        return None;
    }
    Some(t.to_owned())
}

/// Characters nobody sees: they turn the text direction around or have no width, so a name could
/// look exactly like someone else's. They are taken out rather than refused: a VRChat name with
/// one in it must still be able to log in. The joiners U+200C/U+200D stay allowed (emoji and some
/// languages need them).
fn is_hidden(c: char) -> bool {
    matches!(c,
        '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{00AD}'
        | '\u{E0000}'..='\u{E007F}')
}

/// Hub name: trimmed, 1..=40 chars, no control characters; hidden ones are taken out. Shown as text only.
pub fn clean_hub_name(s: &str) -> Option<String> {
    clean(s, MAX_NAME_CHARS)
}

/// VRChat display name as claimed by the app (unverified).
pub fn clean_display_name(s: &str) -> Option<String> {
    clean(s, MAX_DISPLAY_NAME_CHARS)
}

/// `usr_` + UUID.
pub fn is_user_id(s: &str) -> bool {
    s.strip_prefix("usr_").is_some_and(is_uuid)
}

// ---- invite codes ----

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const INVITE_CODE_LEN: usize = 10;

/// Build a code from 10 random bytes (only the low 5 bits of each are used).
pub fn invite_code_from_bytes(bytes: &[u8; INVITE_CODE_LEN]) -> String {
    bytes
        .iter()
        .map(|b| ALPHABET[(*b & 31) as usize] as char)
        .collect()
}

/// `ABCDE-FGHIJ` for showing to people.
pub fn format_invite_code(code: &str) -> String {
    let (a, b) = code.split_at(code.len().min(5));
    if b.is_empty() {
        a.to_owned()
    } else {
        format!("{a}-{b}")
    }
}

/// Accept what people paste: any case, spaces and dashes, the usual look-alikes (I, L, O, U).
/// `None` when it cannot be a code.
pub fn normalize_invite_code(input: &str) -> Option<String> {
    let mut out = String::with_capacity(INVITE_CODE_LEN);
    for c in input.chars() {
        if c == '-' || c.is_whitespace() {
            continue;
        }
        let c = match c.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            c => c,
        };
        if !c.is_ascii() || !ALPHABET.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
        if out.len() > INVITE_CODE_LEN {
            return None;
        }
    }
    (out.len() == INVITE_CODE_LEN).then_some(out)
}

/// Pull a code out of `https://<host>/i/CODE`, `vrcwaypoint://join/CODE` or a bare code.
pub fn code_from_link_or_text(input: &str) -> Option<String> {
    let t = input.trim();
    let tail = t
        .strip_prefix("vrcwaypoint://join/")
        .or_else(|| {
            t.strip_prefix("https://")
                .and_then(|r| r.split_once("/i/").map(|x| x.1))
        })
        .unwrap_or(t);
    // drop a query or fragment
    let tail = tail.split(['?', '#', '/']).next().unwrap_or("");
    normalize_invite_code(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_rules() {
        assert!(Role::Owner.can_kick(Role::Admin));
        assert!(!Role::Owner.can_kick(Role::Owner));
        assert!(Role::Admin.can_kick(Role::Member));
        assert!(!Role::Admin.can_kick(Role::Admin));
        assert!(!Role::Member.can_kick(Role::Member));
        assert!(Role::Owner.can_set_role(Role::Admin));
        assert!(!Role::Owner.can_set_role(Role::Owner));
        assert!(!Role::Admin.can_set_role(Role::Member));
        assert!(Role::Admin.can_edit() && !Role::Member.can_edit());
        assert!(Role::Admin.can_invite() && !Role::Member.can_invite());
        assert!(Role::Owner.can_delete_hub() && !Role::Admin.can_delete_hub());
    }

    #[test]
    fn instances_fill_in_order() {
        let taken = BTreeMap::from([(1, 40), (2, 39), (3, 5)]);
        let pick = |shut: &[u32], mine, avoid: &[u32]| pick_instance(40, &taken, shut, mine, avoid);
        assert_eq!(pick_instance(40, &BTreeMap::new(), &[], None, &[]), Some(1));
        assert_eq!(pick(&[], None, &[]), Some(2));
        assert_eq!(pick(&[2], None, &[]), Some(3));
        assert_eq!(pick(&[], None, &[2, 3]), Some(4));
        // friends stay together: my own instance wins, until my app says it doesn't work
        assert_eq!(pick(&[], Some(1), &[]), Some(1));
        assert_eq!(pick(&[3], Some(3), &[]), Some(3));
        assert_eq!(pick(&[], Some(1), &[1]), Some(2));
        assert_eq!(pick(&[], Some(99), &[]), Some(2));
        let all: Vec<u32> = (1..=MAX_INSTANCES).collect();
        assert_eq!(pick(&[], None, &all), None);
    }

    #[test]
    fn names() {
        assert_eq!(
            clean_hub_name("  Chill Crew ").as_deref(),
            Some("Chill Crew")
        );
        assert!(clean_hub_name("").is_none());
        assert!(clean_hub_name("   ").is_none());
        assert!(clean_hub_name("a\nb").is_none());
        assert!(clean_hub_name(&"x".repeat(41)).is_none());
        assert!(clean_hub_name(&"x".repeat(40)).is_some());
        assert!(clean_display_name("Rezzy ♥").is_some());
        // turned around, zero width: would look like another name
        for (sent, kept) in [
            ("a\u{202E}b", "ab"),
            ("Rez\u{200B}zy", "Rezzy"),
            ("\u{FEFF} x\u{2066}", "x"),
        ] {
            assert_eq!(clean_hub_name(sent).as_deref(), Some(kept));
            assert_eq!(clean_display_name(sent).as_deref(), Some(kept));
        }
        assert!(clean_hub_name("\u{200B}\u{200B}").is_none());
        // joined emoji, other scripts and accents are fine
        for good in ["👩\u{200D}🚀 Crew", "می\u{200C}خواهم", "ひまわり", "Zoë"] {
            assert_eq!(clean_hub_name(good).as_deref(), Some(good));
        }
    }

    #[test]
    fn user_ids() {
        assert!(is_user_id("usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469"));
        assert!(!is_user_id("usr_nope"));
        assert!(!is_user_id("wrld_c1644b5b-3ca4-45b4-97c6-a2a0de70d469"));
    }

    #[test]
    fn codes() {
        let c = invite_code_from_bytes(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 255]);
        assert_eq!(c.len(), 10);
        assert_eq!(normalize_invite_code(&c).as_deref(), Some(c.as_str()));
        assert_eq!(format_invite_code("ABCDEFGHJK"), "ABCDE-FGHJK");
        assert_eq!(
            normalize_invite_code("abcde-fghjk").as_deref(),
            Some("ABCDEFGHJK")
        );
        // look-alikes
        assert_eq!(
            normalize_invite_code("0123456789").as_deref(),
            Some("0123456789")
        );
        assert_eq!(
            normalize_invite_code("OIL23 45678").as_deref(),
            Some("0112345678")
        );
        assert!(normalize_invite_code("ABCDEFGHJ").is_none());
        assert!(normalize_invite_code("ABCDEFGHJKM").is_none());
        assert!(normalize_invite_code("ABCDEFGHJU").is_none());
        assert!(normalize_invite_code("ABCDEFGHJ€").is_none());
    }

    #[test]
    fn links() {
        let want = Some("ABCDEFGHJK".to_owned());
        assert_eq!(
            code_from_link_or_text("vrcwaypoint://join/ABCDE-FGHJK"),
            want
        );
        assert_eq!(
            code_from_link_or_text("https://waypoint.rezzyowo.net/i/ABCDEFGHJK?x=1"),
            want
        );
        assert_eq!(code_from_link_or_text(" abcde fghjk "), want);
        assert_eq!(
            code_from_link_or_text("vrcwaypoint://join/ABCDEFGHJK/extra"),
            want
        );
        assert!(code_from_link_or_text("vrcwaypoint://other/ABCDEFGHJK").is_none());
        assert!(code_from_link_or_text("").is_none());
    }
}
