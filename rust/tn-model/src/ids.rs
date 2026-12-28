//! Object ids (design-docs/workspace-scoping.md section 4): `<kind>_<body>`, where `body` is 16
//! characters of lowercase Crockford base32 (no `i l o u`) holding 48 bits of creation
//! milliseconds and then 32 random bits. Ids of one kind sort by creation time; two minted in
//! the same millisecond by one generator stay ordered (the second is the first plus one).
//!
//! One newtype per kind (`PanelId`, ...), each with a strict parser and serde as a string;
//! [`ObjRef::parse`] reads an id of any kind and says which. [`IdGen`] mints them: the time
//! comes from the caller's clock and the random bits from a seeded generator, so a run with a
//! frozen clock and `TN_ID_SEED` mints the same ids every time.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The base32 alphabet, in ASCII order, so the text of a body sorts as its number.
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
/// Characters of a body.
pub const BODY_LEN: usize = 16;
const RANDOM_BITS: u32 = 32;
const BODY_BITS: u32 = 80;

/// The kinds of object that have minted ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Workspace,
    Panel,
    Dataset,
    Hypothesis,
    Finding,
    Annotation,
    Gap,
    Thread,
    Message,
    Code,
    Group,
    Node,
    Lesson,
    Proposal,
}

impl Kind {
    pub const ALL: [Kind; 14] = [
        Kind::Workspace,
        Kind::Panel,
        Kind::Dataset,
        Kind::Hypothesis,
        Kind::Finding,
        Kind::Annotation,
        Kind::Gap,
        Kind::Thread,
        Kind::Message,
        Kind::Code,
        Kind::Group,
        Kind::Node,
        Kind::Lesson,
        Kind::Proposal,
    ];

    /// The id prefix (before the `_`).
    pub const fn prefix(self) -> &'static str {
        match self {
            Kind::Workspace => "w",
            Kind::Panel => "p",
            Kind::Dataset => "d",
            Kind::Hypothesis => "h",
            Kind::Finding => "f",
            Kind::Annotation => "a",
            Kind::Gap => "g",
            Kind::Thread => "t",
            Kind::Message => "m",
            Kind::Code => "c",
            Kind::Group => "pg",
            Kind::Node => "n",
            Kind::Lesson => "ls",
            Kind::Proposal => "cp",
        }
    }

    /// The kind's name as the wire and the `objects.kind` column spell it.
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Workspace => "workspace",
            Kind::Panel => "panel",
            Kind::Dataset => "dataset",
            Kind::Hypothesis => "hypothesis",
            Kind::Finding => "finding",
            Kind::Annotation => "annotation",
            Kind::Gap => "gap",
            Kind::Thread => "thread",
            Kind::Message => "message",
            Kind::Code => "code",
            Kind::Group => "group",
            Kind::Node => "node",
            Kind::Lesson => "lesson",
            Kind::Proposal => "proposal",
        }
    }

    pub fn from_prefix(prefix: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.prefix() == prefix)
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A string that is not an id (of the kind asked for).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdError {
    pub text: String,
    /// the kind asked for (None: any kind)
    pub want: Option<Kind>,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.want {
            Some(k) => write!(
                f,
                "{:?} is not a {} id ({}_ and 16 base32 characters)",
                self.text,
                k.name(),
                k.prefix()
            ),
            None => write!(
                f,
                "{:?} is not an object id (<kind>_ and 16 base32 characters)",
                self.text
            ),
        }
    }
}

impl std::error::Error for IdError {}

fn body_ok(body: &str) -> bool {
    body.len() == BODY_LEN && body.bytes().all(|b| ALPHABET.contains(&b))
}

/// Split `text` into (kind, body) when it is a well-formed id of some kind.
fn split(text: &str) -> Option<(Kind, &str)> {
    let (prefix, body) = text.split_once('_')?;
    let kind = Kind::from_prefix(prefix)?;
    body_ok(body).then_some((kind, body))
}

/// Is `text` a well-formed id of `kind`?
pub fn is_id(kind: Kind, text: &str) -> bool {
    split(text).is_some_and(|(k, _)| k == kind)
}

/// The kind of a well-formed id, else None.
pub fn kind_of(text: &str) -> Option<Kind> {
    split(text).map(|(k, _)| k)
}

/// The creation milliseconds an id carries.
pub fn created_ms(text: &str) -> Option<i64> {
    let (_, body) = split(text)?;
    Some((decode(body) >> RANDOM_BITS) as i64)
}

fn encode(mut n: u128) -> String {
    let mut out = [0u8; BODY_LEN];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[(n & 31) as usize];
        n >>= 5;
    }
    String::from_utf8(out.to_vec()).unwrap_or_default()
}

fn decode(body: &str) -> u128 {
    body.bytes().fold(0u128, |n, b| {
        let v = ALPHABET.iter().position(|a| *a == b).unwrap_or(0) as u128;
        (n << 5) | v
    })
}

/// Implemented by every id newtype.
pub trait TypedId: Sized + Clone + fmt::Display + AsRef<str> {
    const KIND: Kind;
    /// The id, when `text` is a well-formed id of this kind.
    fn parse(text: &str) -> Result<Self, IdError>;
    fn as_str(&self) -> &str;
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $kind:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            pub const KIND: Kind = Kind::$kind;

            pub fn parse(text: &str) -> Result<Self, IdError> {
                if is_id(Kind::$kind, text) {
                    Ok($name(text.to_string()))
                } else {
                    Err(IdError { text: text.to_string(), want: Some(Kind::$kind) })
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The 16-character body.
            pub fn body(&self) -> &str {
                &self.0[Kind::$kind.prefix().len() + 1..]
            }

            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl TypedId for $name {
            const KIND: Kind = Kind::$kind;
            fn parse(text: &str) -> Result<Self, IdError> {
                $name::parse(text)
            }
            fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Ord for $name {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.body().cmp(other.body())
            }
        }

        impl PartialOrd for $name {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        /// An id reads as its text wherever a `&str` is wanted (stores, messages).
        impl std::ops::Deref for $name {
            type Target = str;
            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl std::str::FromStr for $name {
            type Err = IdError;
            fn from_str(s: &str) -> Result<Self, IdError> {
                $name::parse(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let text = String::deserialize(d)?;
                $name::parse(&text).map_err(serde::de::Error::custom)
            }
        }

        /// A tool argument's schema: a string, as `String`'s (the wire does not change).
        #[cfg(feature = "schemars")]
        impl schemars::JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }
            fn schema_name() -> std::borrow::Cow<'static, str> {
                "String".into()
            }
            fn json_schema(g: &mut schemars::SchemaGenerator) -> schemars::Schema {
                String::json_schema(g)
            }
        }
    };
}

id_type!(
    /// `w_...`
    WorkspaceId,
    Workspace
);
id_type!(
    /// `p_...`
    PanelId,
    Panel
);
id_type!(
    /// `d_...`
    DatasetId,
    Dataset
);
id_type!(
    /// `h_...`
    HypothesisId,
    Hypothesis
);
id_type!(
    /// `f_...`
    FindingId,
    Finding
);
id_type!(
    /// `a_...`
    AnnotationId,
    Annotation
);
id_type!(
    /// `g_...`
    GapId,
    Gap
);
id_type!(
    /// `t_...`
    ThreadId,
    Thread
);
id_type!(
    /// `m_...`
    MessageId,
    Message
);
id_type!(
    /// `c_...`: a code run
    CodeId,
    Code
);
id_type!(
    /// `pg_...`: a panel group
    GroupId,
    Group
);
id_type!(
    /// `n_...`: a graph node the caller named (symptom, assumption, evidence)
    NodeId,
    Node
);
id_type!(
    /// `ls_...`
    LessonId,
    Lesson
);
id_type!(
    /// `cp_...`: a catalog proposal
    ProposalId,
    Proposal
);

/// An id of any kind: what the first-letter dispatches read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjRef {
    kind: Kind,
    id: String,
}

impl ObjRef {
    /// `^(kind)_([0-9a-hjkmnp-tv-z]{16})$`, the kind one of [`Kind::ALL`].
    pub fn parse(text: &str) -> Result<ObjRef, IdError> {
        match split(text) {
            Some((kind, _)) => Ok(ObjRef {
                kind,
                id: text.to_string(),
            }),
            None => Err(IdError {
                text: text.to_string(),
                want: None,
            }),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn as_str(&self) -> &str {
        &self.id
    }
}

impl fmt::Display for ObjRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id)
    }
}

/// splitmix64: small, fast and good enough for the random half of an id (not a secret).
#[derive(Clone, Debug)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Mints ids: 48 bits of the caller's milliseconds, then 32 random bits. Monotonic: a mint
/// whose milliseconds are not past the last one's is the last body plus one, so ids one
/// generator mints never repeat and sort in mint order.
#[derive(Clone, Debug)]
pub struct IdGen {
    rng: SplitMix64,
    last: u128,
}

impl IdGen {
    pub fn seeded(seed: u64) -> IdGen {
        IdGen {
            rng: SplitMix64(seed),
            last: 0,
        }
    }

    /// Seeded from OS entropy (std's per-process random hash keys) and the wall clock.
    pub fn from_entropy() -> IdGen {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        IdGen::seeded(h.finish())
    }

    /// `TN_ID_SEED` (an integer, else an error) when set, else [`IdGen::from_entropy`].
    pub fn from_env() -> Result<IdGen, String> {
        match std::env::var("TN_ID_SEED") {
            Ok(raw) if !raw.trim().is_empty() => raw
                .trim()
                .parse::<u64>()
                .map(IdGen::seeded)
                .map_err(|_| format!("TN_ID_SEED must be a non-negative integer, got {raw:?}")),
            _ => Ok(IdGen::from_entropy()),
        }
    }

    /// A new id of `kind`, created at `now_ms`.
    pub fn mint(&mut self, kind: Kind, now_ms: i64) -> String {
        let ms = (now_ms.max(0) as u128) & ((1u128 << 48) - 1);
        let random = (self.rng.next() >> 32) as u128;
        let mut n = (ms << RANDOM_BITS) | random;
        if (n >> RANDOM_BITS) <= (self.last >> RANDOM_BITS) && self.last != 0 {
            n = (self.last + 1) & ((1u128 << BODY_BITS) - 1);
        }
        self.last = n;
        format!("{}_{}", kind.prefix(), encode(n))
    }

    pub fn mint_typed<T: TypedId>(&mut self, now_ms: i64) -> T {
        let text = self.mint(T::KIND, now_ms);
        T::parse(&text).unwrap_or_else(|_| unreachable!("a minted id parses"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_parse_and_kind() {
        let mut g = IdGen::seeded(7);
        let p = g.mint(Kind::Panel, 1_767_571_200_000);
        assert!(p.starts_with("p_") && p.len() == 18, "{p}");
        assert_eq!(PanelId::parse(&p).unwrap().as_str(), p);
        assert!(DatasetId::parse(&p).is_err());
        assert_eq!(ObjRef::parse(&p).unwrap().kind(), Kind::Panel);
        let pg = g.mint(Kind::Group, 1);
        assert_eq!(ObjRef::parse(&pg).unwrap().kind(), Kind::Group);
        assert_eq!(created_ms(&p), Some(1_767_571_200_000));
        for bad in [
            "p1",
            "p_",
            "p_0123456789abcdeI",
            "p_0123456789abcdei",
            "x_0123456789abcdef",
            "p_0123456789abcdef0",
            "P_0123456789abcdef",
            "p_0123456789abcdef\n",
        ] {
            assert!(ObjRef::parse(bad).is_err(), "{bad}");
        }
        assert!(ObjRef::parse("p_0123456789abcdef").is_ok());
    }

    #[test]
    fn seeded_is_deterministic_and_monotonic() {
        let a: Vec<String> = {
            let mut g = IdGen::seeded(42);
            (0..50).map(|_| g.mint(Kind::Dataset, 1000)).collect()
        };
        let b: Vec<String> = {
            let mut g = IdGen::seeded(42);
            (0..50).map(|_| g.mint(Kind::Dataset, 1000)).collect()
        };
        assert_eq!(a, b);
        let mut sorted = a.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, a, "same-ms mints stay ordered and distinct");
        let mut g = IdGen::seeded(1);
        let x = g.mint_typed::<PanelId>(5);
        let y = g.mint_typed::<PanelId>(4); // the clock went back: still after x
        let z = g.mint_typed::<PanelId>(6);
        assert!(x < y && y < z);
    }

    #[test]
    fn serde_round_trip() {
        let id = IdGen::seeded(3).mint_typed::<FindingId>(9);
        let s = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<FindingId>(&s).unwrap(), id);
        assert!(serde_json::from_str::<FindingId>("\"f1\"").is_err());
    }
}
