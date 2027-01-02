//! Generated static tables: standard ZCL clusters, manufacturer attributes and Tuya
//! datapoints. They live in read-only memory and allocate nothing. They are a separate crate
//! because compiling them dominated the daemon crate's compiler memory; they rebuild only
//! when a table changes. Interpretation stays in the daemon crate.
//!
//! The tables hold no pointers: a string is a byte range in its module's text block ([`Str`]
//! in each module) and a list is an index range in one flat array per element type (`List`).
//! A position-independent executable therefore relocates nothing in them at start, so their
//! pages stay clean, shared and read from the program file only when used, instead of
//! becoming private memory in every process.

/// Defines `Str`, `List` and `Pooled` for a table module whose text block is `$text`.
macro_rules! handles {
    ($text:path) => {
        /// A string of this table: a byte range in its text block.
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub struct Str(u32, u32);
        impl Str {
            pub const fn new(start: u32, end: u32) -> Self {
                Self(start, end)
            }
            pub fn get(self) -> &'static str {
                &$text[self.0 as usize..self.1 as usize]
            }
        }
        impl core::ops::Deref for Str {
            type Target = str;
            fn deref(&self) -> &str {
                self.get()
            }
        }
        impl PartialEq<str> for Str {
            fn eq(&self, other: &str) -> bool {
                self.get() == other
            }
        }
        impl PartialEq<&str> for Str {
            fn eq(&self, other: &&str) -> bool {
                self.get() == *other
            }
        }
        impl core::fmt::Debug for Str {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                core::fmt::Debug::fmt(self.get(), f)
            }
        }
        impl core::fmt::Display for Str {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(self.get())
            }
        }
        impl PartialEq<String> for Str {
            fn eq(&self, other: &String) -> bool {
                self.get() == other
            }
        }
        impl PartialEq<&String> for Str {
            fn eq(&self, other: &&String) -> bool {
                self.get() == *other
            }
        }
        impl PartialEq<Str> for str {
            fn eq(&self, other: &Str) -> bool {
                self == other.get()
            }
        }
        impl PartialEq<Str> for &str {
            fn eq(&self, other: &Str) -> bool {
                *self == other.get()
            }
        }
        impl PartialEq<Str> for String {
            fn eq(&self, other: &Str) -> bool {
                self == other.get()
            }
        }
        // Equal strings share one range (the generator stores each text once), so comparing
        // ranges for equality and texts for order agree.
        impl PartialOrd for Str {
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for Str {
            fn cmp(&self, other: &Self) -> core::cmp::Ordering {
                self.get().cmp(other.get())
            }
        }
        impl AsRef<str> for Str {
            fn as_ref(&self) -> &str {
                self.get()
            }
        }
        impl AsRef<[u8]> for Str {
            fn as_ref(&self) -> &[u8] {
                self.get().as_bytes()
            }
        }
        impl core::borrow::Borrow<str> for Str {
            fn borrow(&self) -> &str {
                self.get()
            }
        }
        impl From<Str> for &'static str {
            fn from(s: Str) -> Self {
                s.get()
            }
        }
        impl From<Str> for String {
            fn from(s: Str) -> Self {
                s.get().to_owned()
            }
        }
        impl serde::Serialize for Str {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.get())
            }
        }

        /// Entry types kept in one flat array of this table.
        pub trait Pooled: Sized + 'static {
            fn pool() -> &'static [Self];
        }

        /// A run of entries in the flat array of `T`: an index range.
        pub struct List<T>(u32, u32, core::marker::PhantomData<fn() -> T>);
        impl<T> Clone for List<T> {
            fn clone(&self) -> Self {
                *self
            }
        }
        impl<T> Copy for List<T> {}
        impl<T> List<T> {
            pub const fn new(start: u32, end: u32) -> Self {
                Self(start, end, core::marker::PhantomData)
            }
        }
        impl<T: Pooled> List<T> {
            pub fn get(self) -> &'static [T] {
                &T::pool()[self.0 as usize..self.1 as usize]
            }
        }
        impl<T: Pooled> core::ops::Deref for List<T> {
            type Target = [T];
            fn deref(&self) -> &[T] {
                self.get()
            }
        }
        impl<T: Pooled> IntoIterator for List<T> {
            type Item = &'static T;
            type IntoIter = core::slice::Iter<'static, T>;
            fn into_iter(self) -> Self::IntoIter {
                self.get().iter()
            }
        }
        impl<T: Pooled + PartialEq> PartialEq for List<T> {
            fn eq(&self, other: &Self) -> bool {
                self.get() == other.get()
            }
        }
        impl<T: Pooled + PartialEq> PartialEq<[T]> for List<T> {
            fn eq(&self, other: &[T]) -> bool {
                self.get() == other
            }
        }
        impl<T: Pooled + PartialEq> PartialEq<&[T]> for List<T> {
            fn eq(&self, other: &&[T]) -> bool {
                self.get() == *other
            }
        }
        impl<T: Pooled + core::fmt::Debug> core::fmt::Debug for List<T> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                core::fmt::Debug::fmt(self.get(), f)
            }
        }
    };
}

pub mod tuya;
pub mod vendor;
pub mod zcl;
