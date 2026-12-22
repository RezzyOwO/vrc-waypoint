//! Build and parse VRChat instance locations (`wrld_…:name~tags`) and launch URLs.
//!
//! Strict by design: every value that ends up on VRChat's
//! command line goes through these types. IDs must be `prefix_` + UUID, instance
//! names are `[A-Za-z0-9-]{1,32}`, regions and access types come from fixed enums,
//! unknown or duplicate tags are rejected, and the location is always rebuilt from
//! the validated fields (never passed through as-is).

use std::fmt;

/// Prefix of a VRChat launch link. Never followed by a trailing `/` (spike S13).
pub const LAUNCH_PREFIX: &str = "vrchat://launch?id=";
/// Windows sometimes normalises the link to this form (spike S5). Accepted on input only.
const LAUNCH_PREFIX_SLASH: &str = "vrchat://launch/?id=";
/// Upper bound for any location/URL we are willing to look at.
pub const MAX_INPUT_LEN: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

fn err<T>(msg: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError(msg.into()))
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, hex digits.
pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

macro_rules! prefixed_id {
    ($name:ident, $prefix:literal, $what:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn parse(s: &str) -> Result<Self, ParseError> {
                match s.strip_prefix($prefix) {
                    Some(rest) if is_uuid(rest) => Ok(Self(s.to_owned())),
                    _ => err(format!(
                        "invalid {} {:?}: expected {}<uuid>",
                        $what,
                        truncate(s),
                        $prefix
                    )),
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl std::str::FromStr for $name {
            type Err = ParseError;
            fn from_str(s: &str) -> Result<Self, ParseError> {
                Self::parse(s)
            }
        }
    };
}

prefixed_id!(WorldId, "wrld_", "world ID");
prefixed_id!(UserId, "usr_", "user ID");
prefixed_id!(GroupId, "grp_", "group ID");

/// Instance name: `[A-Za-z0-9-]{1,32}`. Never starts with `-` so it can't look like a flag.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstanceName(String);

impl InstanceName {
    pub fn parse(s: &str) -> Result<Self, ParseError> {
        let ok_chars = s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
        if s.is_empty() || s.len() > 32 || !ok_chars || s.starts_with('-') {
            return err(format!(
                "invalid instance name {:?}: use 1-32 letters, digits or '-' (not starting with '-')",
                truncate(s)
            ));
        }
        Ok(Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InstanceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for InstanceName {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> {
        Self::parse(s)
    }
}

/// VRChat server regions. Codes as they appear in instance strings (spike S6 saw `eu`, `use`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    /// US West (`us`)
    UsWest,
    /// US East (`use`)
    UsEast,
    /// Europe (`eu`)
    Europe,
    /// Japan (`jp`)
    Japan,
}

impl Region {
    pub const ALL: [Region; 4] = [
        Region::UsWest,
        Region::UsEast,
        Region::Europe,
        Region::Japan,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Region::UsWest => "us",
            Region::UsEast => "use",
            Region::Europe => "eu",
            Region::Japan => "jp",
        }
    }

    pub fn parse(s: &str) -> Result<Self, ParseError> {
        Region::ALL.into_iter().find(|r| r.code() == s).map_or_else(
            || {
                err(format!(
                    "invalid region {:?}: use us, use, eu or jp",
                    truncate(s)
                ))
            },
            Ok,
        )
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::str::FromStr for Region {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> {
        Self::parse(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupAccess {
    Public,
    Plus,
    Members,
}

impl GroupAccess {
    pub fn code(self) -> &'static str {
        match self {
            GroupAccess::Public => "public",
            GroupAccess::Plus => "plus",
            GroupAccess::Members => "members",
        }
    }

    pub fn parse(s: &str) -> Result<Self, ParseError> {
        match s {
            "public" => Ok(GroupAccess::Public),
            "plus" => Ok(GroupAccess::Plus),
            "members" => Ok(GroupAccess::Members),
            _ => err(format!(
                "invalid group access type {:?}: use public, plus or members",
                truncate(s)
            )),
        }
    }
}

/// Who may enter the instance. Maps 1:1 to VRChat's instance tags.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Access {
    /// no tag
    Public,
    /// `~hidden(usr_…)`: the group homeworld default (spike S1).
    FriendsPlus { owner: UserId },
    /// `~friends(usr_…)`
    Friends { owner: UserId },
    /// `~private(usr_…)~canRequestInvite`
    InvitePlus { owner: UserId },
    /// `~private(usr_…)`
    Invite { owner: UserId },
    /// `~group(grp_…)~groupAccessType(…)`
    Group { group: GroupId, access: GroupAccess },
}

/// A fully validated instance location.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Instance {
    pub world: WorldId,
    pub name: InstanceName,
    pub access: Access,
    pub region: Region,
}

impl Instance {
    /// The `n`-th instance of the same place: `Home`, `Home-2`, `Home-3`, …
    /// Everything but the name stays the same. A long name is cut so the number still fits.
    pub fn numbered(&self, n: u32) -> Instance {
        if n <= 1 {
            return self.clone();
        }
        let tail = format!("-{n}");
        let base = self.name.as_str();
        let keep = base.len().min(32 - tail.len());
        Instance {
            name: InstanceName(format!("{}{tail}", &base[..keep])),
            ..self.clone()
        }
    }

    /// The same place with `owner` as its host. It becomes Friends+: the other personal types
    /// would only let in people that account knows. Public and group instances have no personal
    /// owner and stay as they are.
    pub fn hosted_by(&self, owner: &UserId) -> Instance {
        let access = match &self.access {
            Access::Public | Access::Group { .. } => self.access.clone(),
            _ => Access::FriendsPlus {
                owner: owner.clone(),
            },
        };
        Instance {
            access,
            ..self.clone()
        }
    }

    /// The location string, e.g. `wrld_…:Home~hidden(usr_…)~region(eu)`.
    pub fn location(&self) -> String {
        let mut s = format!("{}:{}", self.world, self.name);
        match &self.access {
            Access::Public => {}
            Access::FriendsPlus { owner } => s.push_str(&format!("~hidden({owner})")),
            Access::Friends { owner } => s.push_str(&format!("~friends({owner})")),
            Access::InvitePlus { owner } => {
                s.push_str(&format!("~private({owner})~canRequestInvite"))
            }
            Access::Invite { owner } => s.push_str(&format!("~private({owner})")),
            Access::Group { group, access } => s.push_str(&format!(
                "~group({group})~groupAccessType({})",
                access.code()
            )),
        }
        s.push_str(&format!("~region({})", self.region));
        s
    }

    /// `vrchat://launch?id=<location>`, no trailing slash.
    pub fn launch_url(&self) -> String {
        format!("{LAUNCH_PREFIX}{}", self.location())
    }

    /// Parse either a bare location or a `vrchat://launch?id=` link.
    pub fn parse_any(input: &str) -> Result<Self, ParseError> {
        let input = input.trim();
        if input.starts_with("vrchat:") {
            Self::parse_launch_url(input)
        } else {
            Self::parse_location(input)
        }
    }

    /// Parse `vrchat://launch?id=<location>`. Nothing else is accepted: no other
    /// query parameters, no fragment, no trailing slash.
    pub fn parse_launch_url(url: &str) -> Result<Self, ParseError> {
        check_len(url)?;
        let loc = url
            .strip_prefix(LAUNCH_PREFIX)
            .or_else(|| url.strip_prefix(LAUNCH_PREFIX_SLASH))
            .map_or_else(|| err("not a vrchat://launch?id= link"), Ok)?;
        Self::parse_location(loc)
    }

    /// Parse `wrld_…:name~tag~tag(value)…`. Region is required so every member
    /// builds the exact same string.
    pub fn parse_location(loc: &str) -> Result<Self, ParseError> {
        check_len(loc)?;
        if loc.ends_with('/') {
            return err("location ends with '/': a trailing slash becomes part of the instance ID (spike S13)");
        }
        if let Some(c) = loc.chars().find(|c| !(c.is_ascii_graphic())) {
            return err(format!("location contains a forbidden character {c:?}"));
        }
        let (world, rest) = loc
            .split_once(':')
            .map_or_else(|| err("location must look like wrld_<uuid>:<name>~…"), Ok)?;
        let world = WorldId::parse(world)?;
        let mut parts = rest.split('~');
        let name = InstanceName::parse(parts.next().unwrap_or(""))?;

        let mut hidden = None;
        let mut friends = None;
        let mut private = None;
        let mut can_request_invite = false;
        let mut group = None;
        let mut group_access = None;
        let mut region = None;

        for tag in parts {
            let (key, value) = split_tag(tag)?;
            let dup = || err(format!("duplicate tag ~{key}"));
            match (key, value) {
                ("hidden", Some(v)) => {
                    set_once(&mut hidden, UserId::parse(v)?).or_else(|_| dup())?
                }
                ("friends", Some(v)) => {
                    set_once(&mut friends, UserId::parse(v)?).or_else(|_| dup())?
                }
                ("private", Some(v)) => {
                    set_once(&mut private, UserId::parse(v)?).or_else(|_| dup())?
                }
                ("canRequestInvite", None) => {
                    if can_request_invite {
                        return err(format!("duplicate tag ~{key}"));
                    }
                    can_request_invite = true;
                }
                ("group", Some(v)) => {
                    set_once(&mut group, GroupId::parse(v)?).or_else(|_| dup())?
                }
                ("groupAccessType", Some(v)) => {
                    set_once(&mut group_access, GroupAccess::parse(v)?).or_else(|_| dup())?
                }
                ("region", Some(v)) => {
                    set_once(&mut region, Region::parse(v)?).or_else(|_| dup())?
                }
                _ => return err(format!("unsupported instance tag ~{}", truncate(tag))),
            }
        }

        let region = region.map_or_else(|| err("missing ~region(…) tag"), Ok)?;
        let owners = [
            hidden.is_some(),
            friends.is_some(),
            private.is_some(),
            group.is_some(),
        ]
        .iter()
        .filter(|x| **x)
        .count();
        if owners > 1 {
            return err("conflicting access tags: use only one of hidden/friends/private/group");
        }
        if can_request_invite && private.is_none() {
            return err("~canRequestInvite is only valid with ~private(…)");
        }
        if group_access.is_some() && group.is_none() {
            return err("~groupAccessType(…) is only valid with ~group(…)");
        }

        let access = if let Some(owner) = hidden {
            Access::FriendsPlus { owner }
        } else if let Some(owner) = friends {
            Access::Friends { owner }
        } else if let Some(owner) = private {
            if can_request_invite {
                Access::InvitePlus { owner }
            } else {
                Access::Invite { owner }
            }
        } else if let Some(group) = group {
            let access =
                group_access.map_or_else(|| err("~group(…) needs ~groupAccessType(…)"), Ok)?;
            Access::Group { group, access }
        } else {
            Access::Public
        };

        Ok(Instance {
            world,
            name,
            access,
            region,
        })
    }
}

impl fmt::Display for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.location())
    }
}

fn check_len(s: &str) -> Result<(), ParseError> {
    if s.len() > MAX_INPUT_LEN {
        return err(format!(
            "input too long ({} bytes, max {MAX_INPUT_LEN})",
            s.len()
        ));
    }
    Ok(())
}

fn set_once<T>(slot: &mut Option<T>, v: T) -> Result<(), ()> {
    if slot.is_some() {
        return Err(());
    }
    *slot = Some(v);
    Ok(())
}

/// `key` or `key(value)`.
fn split_tag(tag: &str) -> Result<(&str, Option<&str>), ParseError> {
    match tag.find('(') {
        None => {
            if tag.is_empty() || !tag.bytes().all(|c| c.is_ascii_alphabetic()) {
                return err(format!("malformed instance tag ~{}", truncate(tag)));
            }
            Ok((tag, None))
        }
        Some(i) => {
            let key = &tag[..i];
            let value = tag[i + 1..].strip_suffix(')').map_or_else(
                || err(format!("malformed instance tag ~{}", truncate(tag))),
                Ok,
            )?;
            if key.is_empty()
                || !key.bytes().all(|c| c.is_ascii_alphabetic())
                || value.contains(['(', ')'])
            {
                return err(format!("malformed instance tag ~{}", truncate(tag)));
            }
            Ok((key, Some(value)))
        }
    }
}

/// Keep error messages short when someone pastes garbage.
fn truncate(s: &str) -> String {
    const MAX: usize = 60;
    if s.chars().count() <= MAX {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(MAX).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: &str = "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b";
    const U: &str = "usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469";
    const G: &str = "grp_71a7ff59-112c-4e78-a990-c7cc650776e5";

    fn inst(access: Access, region: Region) -> Instance {
        Instance {
            world: WorldId::parse(W).unwrap(),
            name: InstanceName::parse("Home").unwrap(),
            access,
            region,
        }
    }

    fn owner() -> UserId {
        UserId::parse(U).unwrap()
    }

    #[test]
    fn builds_every_access_type() {
        let g = GroupId::parse(G).unwrap();
        let cases = [
            (
                inst(Access::Public, Region::Europe),
                format!("{W}:Home~region(eu)"),
            ),
            (
                inst(Access::FriendsPlus { owner: owner() }, Region::Europe),
                format!("{W}:Home~hidden({U})~region(eu)"),
            ),
            (
                inst(Access::Friends { owner: owner() }, Region::UsEast),
                format!("{W}:Home~friends({U})~region(use)"),
            ),
            (
                inst(Access::InvitePlus { owner: owner() }, Region::UsWest),
                format!("{W}:Home~private({U})~canRequestInvite~region(us)"),
            ),
            (
                inst(Access::Invite { owner: owner() }, Region::Japan),
                format!("{W}:Home~private({U})~region(jp)"),
            ),
            (
                inst(
                    Access::Group {
                        group: g.clone(),
                        access: GroupAccess::Plus,
                    },
                    Region::Europe,
                ),
                format!("{W}:Home~group({G})~groupAccessType(plus)~region(eu)"),
            ),
            (
                inst(
                    Access::Group {
                        group: g,
                        access: GroupAccess::Members,
                    },
                    Region::Europe,
                ),
                format!("{W}:Home~group({G})~groupAccessType(members)~region(eu)"),
            ),
        ];
        for (i, expected) in cases {
            assert_eq!(i.location(), expected);
            // round trip: build -> parse -> same value -> same string
            let back = Instance::parse_location(&expected).unwrap();
            assert_eq!(back, i);
            assert_eq!(back.location(), expected);
            let url = i.launch_url();
            assert_eq!(url, format!("vrchat://launch?id={expected}"));
            assert!(!url.ends_with('/'));
            assert_eq!(Instance::parse_launch_url(&url).unwrap(), i);
            assert_eq!(Instance::parse_any(&url).unwrap(), i);
            assert_eq!(Instance::parse_any(&expected).unwrap(), i);
        }
    }

    #[test]
    fn parses_spike_log_location() {
        // shape seen in the spike log (S6): numeric instance name, ~private(usr)~region(use)
        let loc = format!("{W}:18119~private({U})~region(use)");
        let i = Instance::parse_location(&loc).unwrap();
        assert_eq!(i.name.as_str(), "18119");
        assert_eq!(i.region, Region::UsEast);
        assert!(matches!(i.access, Access::Invite { .. }));
    }

    #[test]
    fn tag_order_is_normalised() {
        let messy = format!("{W}:Home~region(eu)~canRequestInvite~private({U})");
        let i = Instance::parse_location(&messy).unwrap();
        assert_eq!(
            i.location(),
            format!("{W}:Home~private({U})~canRequestInvite~region(eu)")
        );
    }

    #[test]
    fn numbered_instances_differ_only_in_the_name() {
        let i = inst(Access::FriendsPlus { owner: owner() }, Region::Europe);
        assert_eq!(i.numbered(0), i);
        assert_eq!(i.numbered(1), i);
        let two = i.numbered(2);
        assert_eq!(two.location(), i.location().replace(":Home~", ":Home-2~"));
        assert_eq!(Instance::parse_location(&two.location()).unwrap(), two);
        let long = Instance {
            name: InstanceName::parse(&"a".repeat(32)).unwrap(),
            ..i
        };
        let n = long.numbered(50);
        assert_eq!(n.name.as_str(), format!("{}-50", "a".repeat(29)));
        assert!(Instance::parse_location(&n.location()).is_ok());
    }

    #[test]
    fn accepts_windows_normalised_link() {
        let url = format!("vrchat://launch/?id={W}:Home~region(eu)");
        assert!(Instance::parse_launch_url(&url).is_ok());
    }

    #[test]
    fn rejects_bad_input() {
        let bad = [
            // trailing slash (S13)
            format!("{W}:Home~region(eu)/"),
            // missing region
            format!("{W}:Home~hidden({U})"),
            // argument injection attempts
            format!("{W}:Home~region(eu) -logFile C:\\x"),
            format!("{W}:Home~region(eu)\"--x"),
            format!("{W}:-logFile~region(eu)"),
            format!("{W}:Home~region(eu)\t"),
            // bad IDs
            "wrld_123:Home~region(eu)".to_string(),
            format!("{W}x:Home~region(eu)"),
            format!("{W}:Home~hidden(usr_nope)~region(eu)"),
            format!("{W}:Home~hidden({G})~region(eu)"),
            // bad names
            format!("{W}:~region(eu)"),
            format!("{W}:Hömé~region(eu)"),
            format!("{W}:{}~region(eu)", "a".repeat(33)),
            format!("{W}:Home Sweet~region(eu)"),
            // bad / unknown / duplicate tags
            format!("{W}:Home~region(mars)"),
            format!("{W}:Home~region(eu)~region(eu)"),
            format!("{W}:Home~nonce(abc)~region(eu)"),
            format!("{W}:Home~hidden({U})~friends({U})~region(eu)"),
            format!("{W}:Home~canRequestInvite~region(eu)"),
            format!("{W}:Home~group({G})~region(eu)"),
            format!("{W}:Home~groupAccessType(plus)~region(eu)"),
            format!("{W}:Home~hidden(({U}))~region(eu)"),
            format!("{W}:Home~~region(eu)"),
            format!("{W}:Home~region(eu"),
            // no colon
            W.to_string(),
            // way too long
            format!("{W}:Home~region(eu){}", "~".repeat(600)),
        ];
        for b in &bad {
            assert!(Instance::parse_location(b).is_err(), "should reject {b:?}");
        }
        let bad_urls = [
            format!("vrchat://launch?id={W}:Home~region(eu)/"),
            format!("vrchat://launch?id={W}:Home~region(eu)&ref=x"),
            format!("vrchat://launch?ref=x&id={W}:Home~region(eu)"),
            format!("vrchat://launch?id={W}:Home~region(eu)#x"),
            format!("steam://run/438100//vrchat://launch?id={W}:Home~region(eu)"),
            format!("https://vrchat.com/home/launch?worldId={W}"),
        ];
        for b in &bad_urls {
            assert!(Instance::parse_any(b).is_err(), "should reject {b:?}");
        }
    }

    #[test]
    fn never_panics_on_junk() {
        // poor man's fuzz: every prefix and some byte mutations of a valid string
        let good = format!("{W}:Home~private({U})~canRequestInvite~region(eu)");
        for i in 0..=good.len() {
            if good.is_char_boundary(i) {
                let _ = Instance::parse_any(&good[..i]);
            }
        }
        let junk = ['(', ')', '~', ':', '/', ' ', '\0', 'é', '-', '"'];
        for i in 0..good.len() {
            for j in junk {
                let mut s: Vec<char> = good.chars().collect();
                if i < s.len() {
                    s[i] = j;
                }
                let s: String = s.into_iter().collect();
                if let Ok(parsed) = Instance::parse_any(&s) {
                    // anything accepted must rebuild to a string that parses to the same value
                    assert_eq!(
                        Instance::parse_location(&parsed.location()).unwrap(),
                        parsed
                    );
                }
            }
        }
    }

    #[test]
    fn another_host() {
        let owner = UserId::parse(U).unwrap();
        let other = UserId::parse("usr_11111111-2222-4333-8444-555555555555").unwrap();
        let want = inst(
            Access::FriendsPlus {
                owner: other.clone(),
            },
            Region::Europe,
        );
        for access in [
            Access::FriendsPlus {
                owner: owner.clone(),
            },
            Access::Friends {
                owner: owner.clone(),
            },
            Access::InvitePlus {
                owner: owner.clone(),
            },
            Access::Invite { owner },
        ] {
            assert_eq!(inst(access, Region::Europe).hosted_by(&other), want);
        }
        let group = Access::Group {
            group: GroupId::parse(G).unwrap(),
            access: GroupAccess::Public,
        };
        for access in [Access::Public, group] {
            let i = inst(access, Region::Europe);
            assert_eq!(i.hosted_by(&other), i, "no personal owner to replace");
        }
    }
}
