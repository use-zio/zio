//! Compact interned symbols (`Sym`, 4 bytes, `Copy`), shared strings (`ZStr`, 8 bytes),
//! and boxed list pairs (`ListPair`, 8 bytes behind `Arc`) enabling `size_of::<Value>() == 16`
//! with zero `unsafe`.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use im::Vector;
use parking_lot::RwLock;

use crate::value::Value;

// ── Global Symbol Interner (zero unsafe, O(1) Copy & u32 equality) ───────────

struct InternTable {
    map: HashMap<&'static str, Sym>,
    vec: Vec<&'static str>,
}

static INTERNER: OnceLock<RwLock<InternTable>> = OnceLock::new();

#[inline]
fn interner() -> &'static RwLock<InternTable> {
    INTERNER.get_or_init(|| {
        RwLock::new(InternTable {
            map: HashMap::with_capacity(2048),
            vec: Vec::with_capacity(2048),
        })
    })
}

/// Interned immutable symbol/keyword identifier (4 bytes, `Copy`).
///
/// Equality and hashing compare the compact `u32` ID directly without locking;
/// `as_str()` / `Deref<Target = str>` resolves the canonical `&'static str`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sym(NonZeroU32);

impl Sym {
    #[inline]
    pub fn intern(s: &str) -> Self {
        let lock = interner();
        {
            let guard = lock.read();
            if let Some(&sym) = guard.map.get(s) {
                return sym;
            }
        }
        let mut guard = lock.write();
        if let Some(&sym) = guard.map.get(s) {
            return sym;
        }
        let idx = guard.vec.len();
        let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
        let id = NonZeroU32::new(
            u32::try_from(idx + 1).expect("symbol interner overflow (> 4B unique symbols)"),
        )
        .expect("non-zero");
        let sym = Sym(id);
        guard.vec.push(leaked);
        guard.map.insert(leaked, sym);
        sym
    }

    #[inline]
    pub fn as_str(self) -> &'static str {
        let guard = interner().read();
        guard.vec[(self.0.get() - 1) as usize]
    }
}

impl Deref for Sym {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Sym {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Sym {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Sym {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl Ord for Sym {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        if self.0 == other.0 {
            Ordering::Equal
        } else {
            self.as_str().cmp(other.as_str())
        }
    }
}

impl PartialOrd for Sym {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq<str> for Sym {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Sym {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for Sym {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<Sym> for &str {
    #[inline]
    fn eq(&self, other: &Sym) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<Sym> for String {
    #[inline]
    fn eq(&self, other: &Sym) -> bool {
        self.as_str() == other.as_str()
    }
}

impl From<&str> for Sym {
    #[inline]
    fn from(s: &str) -> Self {
        Sym::intern(s)
    }
}

impl From<String> for Sym {
    #[inline]
    fn from(s: String) -> Self {
        Sym::intern(&s)
    }
}

impl From<&String> for Sym {
    #[inline]
    fn from(s: &String) -> Self {
        Sym::intern(s.as_str())
    }
}

impl From<Sym> for String {
    #[inline]
    fn from(s: Sym) -> Self {
        s.as_str().to_owned()
    }
}

impl From<&Sym> for String {
    #[inline]
    fn from(s: &Sym) -> Self {
        s.as_str().to_owned()
    }
}

// ── Shared 8-Byte String Handle (`ZStr`) ─────────────────────────────────────

/// Shared immutable string handle (8 bytes, O(1) `Clone`).
#[derive(Clone, Eq)]
pub struct ZStr(Arc<String>);

impl ZStr {
    #[inline]
    pub fn new(s: String) -> Self {
        Self(Arc::new(s))
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl Deref for ZStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<str> for ZStr {
    #[inline]
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<[u8]> for ZStr {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl Borrow<str> for ZStr {
    #[inline]
    fn borrow(&self) -> &str {
        self.0.as_str()
    }
}

impl PartialEq for ZStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

impl PartialEq<str> for ZStr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.0.as_str() == other
    }
}

impl PartialEq<&str> for ZStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.0.as_str() == *other
    }
}

impl PartialEq<String> for ZStr {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.0.as_str() == other.as_str()
    }
}

impl PartialEq<ZStr> for &str {
    #[inline]
    fn eq(&self, other: &ZStr) -> bool {
        *self == other.0.as_str()
    }
}

impl PartialEq<ZStr> for String {
    #[inline]
    fn eq(&self, other: &ZStr) -> bool {
        self.as_str() == other.0.as_str()
    }
}

impl Ord for ZStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.as_str().cmp(other.0.as_str())
    }
}

impl PartialOrd for ZStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Hash for ZStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.as_str().hash(state);
    }
}

impl fmt::Display for ZStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

impl fmt::Debug for ZStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0.as_str(), f)
    }
}

impl From<String> for ZStr {
    #[inline]
    fn from(s: String) -> Self {
        Self(Arc::new(s))
    }
}

impl From<&str> for ZStr {
    #[inline]
    fn from(s: &str) -> Self {
        Self(Arc::new(s.to_owned()))
    }
}

impl From<&String> for ZStr {
    #[inline]
    fn from(s: &String) -> Self {
        Self(Arc::new(s.clone()))
    }
}

impl From<Arc<String>> for ZStr {
    #[inline]
    fn from(s: Arc<String>) -> Self {
        Self(s)
    }
}

impl From<ZStr> for String {
    #[inline]
    fn from(s: ZStr) -> Self {
        (*s.0).clone()
    }
}

impl From<&ZStr> for String {
    #[inline]
    fn from(s: &ZStr) -> Self {
        (*s.0).clone()
    }
}

impl FromIterator<char> for ZStr {
    #[inline]
    fn from_iter<I: IntoIterator<Item = char>>(iter: I) -> Self {
        Self::new(iter.into_iter().collect())
    }
}

impl<'a> FromIterator<&'a char> for ZStr {
    #[inline]
    fn from_iter<I: IntoIterator<Item = &'a char>>(iter: I) -> Self {
        Self::new(iter.into_iter().copied().collect())
    }
}

// ── Boxed List Pair (`ListPair`, 8 bytes behind `Arc`) ───────────────────────

/// Boxed payload of `Value::List(Arc<ListPair>)` so `Value` stays 16 bytes.
#[derive(Clone)]
pub struct ListPair {
    pub items: Arc<Vector<Value>>,
    pub tail: Option<Value>,
}

impl fmt::Debug for ListPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.items, f)?;
        f.write_str(", ")?;
        fmt::Debug::fmt(&self.tail, f)
    }
}

const _: () = assert!(std::mem::size_of::<Sym>() == 4);
const _: () = assert!(std::mem::size_of::<ZStr>() == std::mem::size_of::<usize>());
const _: () = assert!(std::mem::size_of::<Arc<ListPair>>() == std::mem::size_of::<usize>());
