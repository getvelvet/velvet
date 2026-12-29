//! Statically linked SQLite 3 connection, statement, row, and parameter layer.
//!
//! Wraps `rusqlite::Connection` (opened `SQLITE_OPEN_NO_MUTEX` behind a Rust
//! `std::sync::Mutex`, zero `unsafe`) with:
//! - Prepared-statement LRU caching for all hot DML/SELECT queries
//! - Asynchronous `SQLITE_BUSY` / `SQLITE_LOCKED` retries on autocommit and
//!   `BEGIN` statements so Tokio worker threads never sleep in C busy handlers
//! - Cooperative `tokio::task::consume_budget().await` yielding before
//!   statements (skipped on `COMMIT` / `ROLLBACK`) so large bulk publishes never
//!   starve concurrent foreground readers
//! - Zero-materialization streaming scans: `for_each` for full-table cache loads,
//!   `try_for_each` for a scan that can stop early
//! - An [`OpenLease`] in every connection to a database file, released once
//!   that connection has closed its descriptors (see [`crate::stamp`])

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result as AnyResult;
use rusqlite::{ErrorCode, OpenFlags, types::ValueRef};

use crate::stamp::OpenLease;

pub use rusqlite::Error;
pub use rusqlite::types::Value;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Minimum bundled SQLite version (3.51.3 fixed the WAL-reset race).
#[cfg(test)]
pub const MIN_SQLITE_VERSION: i32 = 3_051_003;

/// Returns the statically linked SQLite version number (e.g. `3054001`).
#[cfg(test)]
pub fn version_number() -> i32 {
    rusqlite::version_number()
}

/// Borrowed SQL parameter avoiding heap allocations on hot query paths.
#[derive(Debug, Clone)]
pub enum Param<'a> {
    Null,
    Integer(i64),
    Real(f64),
    Text(Cow<'a, str>),
    Blob(Cow<'a, [u8]>),
    /// Fallible conversion deferred until bind time (e.g. `u64` > `i64::MAX`).
    OutOfRange(String),
}

impl Param<'_> {
    #[cfg(test)]
    pub(crate) fn into_value(self) -> Result<Value> {
        Ok(match self {
            Param::Null => Value::Null,
            Param::Integer(v) => Value::Integer(v),
            Param::Real(v) => Value::Real(v),
            Param::Text(s) => Value::Text(s.into_owned()),
            Param::Blob(b) => Value::Blob(b.into_owned()),
            Param::OutOfRange(msg) => {
                return Err(Error::ToSqlConversionFailure(
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, msg).into(),
                ));
            }
        })
    }

    fn bind_at(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        match self {
            Param::Null => stmt.raw_bind_parameter(idx, rusqlite::types::Null),
            Param::Integer(v) => stmt.raw_bind_parameter(idx, *v),
            Param::Real(v) => stmt.raw_bind_parameter(idx, *v),
            Param::Text(s) => stmt.raw_bind_parameter(idx, s.as_ref()),
            Param::Blob(b) => stmt.raw_bind_parameter(idx, b.as_ref()),
            Param::OutOfRange(msg) => Err(Error::ToSqlConversionFailure(
                std::io::Error::new(std::io::ErrorKind::InvalidInput, msg.clone()).into(),
            )),
        }
    }
}

pub trait IntoParam<'a> {
    fn into_param(self) -> Param<'a>;
}

impl<'a> IntoParam<'a> for Param<'a> {
    fn into_param(self) -> Param<'a> {
        self
    }
}

impl<'a> IntoParam<'a> for Value {
    fn into_param(self) -> Param<'a> {
        match self {
            Value::Null => Param::Null,
            Value::Integer(v) => Param::Integer(v),
            Value::Real(v) => Param::Real(v),
            Value::Text(s) => Param::Text(Cow::Owned(s)),
            Value::Blob(b) => Param::Blob(Cow::Owned(b)),
        }
    }
}

impl<'a> IntoParam<'a> for &'a Value {
    fn into_param(self) -> Param<'a> {
        match self {
            Value::Null => Param::Null,
            Value::Integer(v) => Param::Integer(*v),
            Value::Real(v) => Param::Real(*v),
            Value::Text(s) => Param::Text(Cow::Borrowed(s.as_str())),
            Value::Blob(b) => Param::Blob(Cow::Borrowed(b.as_slice())),
        }
    }
}

impl<'a> IntoParam<'a> for i64 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(self)
    }
}

impl<'a> IntoParam<'a> for &i64 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(*self)
    }
}

impl<'a> IntoParam<'a> for i32 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for &i32 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(*self))
    }
}

impl<'a> IntoParam<'a> for i16 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for i8 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for isize {
    fn into_param(self) -> Param<'a> {
        match i64::try_from(self) {
            Ok(v) => Param::Integer(v),
            Err(_) => Param::OutOfRange(format!("isize {self} out of SQLite i64 range")),
        }
    }
}

impl<'a> IntoParam<'a> for u8 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for u16 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for u32 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for &u32 {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(*self))
    }
}

impl<'a> IntoParam<'a> for u64 {
    fn into_param(self) -> Param<'a> {
        match i64::try_from(self) {
            Ok(v) => Param::Integer(v),
            Err(_) => Param::OutOfRange(format!("u64 {self} out of SQLite i64 range")),
        }
    }
}

impl<'a> IntoParam<'a> for &u64 {
    fn into_param(self) -> Param<'a> {
        (*self).into_param()
    }
}

impl<'a> IntoParam<'a> for usize {
    fn into_param(self) -> Param<'a> {
        match i64::try_from(self) {
            Ok(v) => Param::Integer(v),
            Err(_) => Param::OutOfRange(format!("usize {self} out of SQLite i64 range")),
        }
    }
}

impl<'a> IntoParam<'a> for f64 {
    fn into_param(self) -> Param<'a> {
        Param::Real(self)
    }
}

impl<'a> IntoParam<'a> for f32 {
    fn into_param(self) -> Param<'a> {
        Param::Real(f64::from(self))
    }
}

impl<'a> IntoParam<'a> for bool {
    fn into_param(self) -> Param<'a> {
        Param::Integer(i64::from(self))
    }
}

impl<'a> IntoParam<'a> for &'a str {
    fn into_param(self) -> Param<'a> {
        Param::Text(Cow::Borrowed(self))
    }
}

impl<'a> IntoParam<'a> for &'a &'a str {
    fn into_param(self) -> Param<'a> {
        Param::Text(Cow::Borrowed(*self))
    }
}

impl<'a> IntoParam<'a> for String {
    fn into_param(self) -> Param<'a> {
        Param::Text(Cow::Owned(self))
    }
}

impl<'a> IntoParam<'a> for &'a String {
    fn into_param(self) -> Param<'a> {
        Param::Text(Cow::Borrowed(self.as_str()))
    }
}

impl<'a> IntoParam<'a> for Cow<'a, str> {
    fn into_param(self) -> Param<'a> {
        Param::Text(self)
    }
}

impl<'a> IntoParam<'a> for &'a [u8] {
    fn into_param(self) -> Param<'a> {
        Param::Blob(Cow::Borrowed(self))
    }
}

impl<'a> IntoParam<'a> for Vec<u8> {
    fn into_param(self) -> Param<'a> {
        Param::Blob(Cow::Owned(self))
    }
}

impl<'a> IntoParam<'a> for &'a Vec<u8> {
    fn into_param(self) -> Param<'a> {
        Param::Blob(Cow::Borrowed(self.as_slice()))
    }
}

impl<'a, T: IntoParam<'a>> IntoParam<'a> for Option<T> {
    fn into_param(self) -> Param<'a> {
        match self {
            Some(v) => v.into_param(),
            None => Param::Null,
        }
    }
}

impl<'a, T> IntoParam<'a> for &'a Option<T>
where
    &'a T: IntoParam<'a>,
{
    fn into_param(self) -> Param<'a> {
        match self {
            Some(v) => v.into_param(),
            None => Param::Null,
        }
    }
}

/// Bind positional parameters to a prepared `rusqlite::Statement`.
///
/// Mirrors Turso's parameter-count tolerance (extra params beyond
/// `stmt.parameter_count()` are ignored and unbound parameters stay NULL).
pub trait IntoParams {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()>;
}

impl IntoParams for () {
    fn bind(&self, _stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        Ok(())
    }
}

impl<T: IntoParams + ?Sized> IntoParams for &T {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        (*self).bind(stmt)
    }
}

impl<'a> IntoParams for [Param<'a>] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        let count = stmt.parameter_count();
        for (i, param) in self.iter().take(count).enumerate() {
            param.bind_at(stmt, i + 1)?;
        }
        Ok(())
    }
}

impl<'a, const N: usize> IntoParams for [Param<'a>; N] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl<'a> IntoParams for Vec<Param<'a>> {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for [Value] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        let count = stmt.parameter_count();
        for (i, v) in self.iter().take(count).enumerate() {
            v.into_param().bind_at(stmt, i + 1)?;
        }
        Ok(())
    }
}

impl<const N: usize> IntoParams for [Value; N] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for Vec<Value> {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for [String] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        let count = stmt.parameter_count();
        for (i, s) in self.iter().take(count).enumerate() {
            stmt.raw_bind_parameter(i + 1, s.as_str())?;
        }
        Ok(())
    }
}

impl<const N: usize> IntoParams for [String; N] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for Vec<String> {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for [&str] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        let count = stmt.parameter_count();
        for (i, s) in self.iter().take(count).enumerate() {
            stmt.raw_bind_parameter(i + 1, *s)?;
        }
        Ok(())
    }
}

impl<const N: usize> IntoParams for [&str; N] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for [i64] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        let count = stmt.parameter_count();
        for (i, v) in self.iter().take(count).enumerate() {
            stmt.raw_bind_parameter(i + 1, *v)?;
        }
        Ok(())
    }
}

impl<const N: usize> IntoParams for [i64; N] {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

impl IntoParams for Vec<i64> {
    fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        self.as_slice().bind(stmt)
    }
}

trait BindOne {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()>;
}

macro_rules! impl_bind_one_copy {
    ($($t:ty),+ $(,)?) => {
        $(
            impl BindOne for $t {
                fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
                    (*self).into_param().bind_at(stmt, idx)
                }
            }
            impl BindOne for &$t {
                fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
                    (**self).into_param().bind_at(stmt, idx)
                }
            }
        )+
    };
}

impl_bind_one_copy!(
    i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64, bool
);

impl BindOne for str {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, self)
    }
}

impl BindOne for &str {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, *self)
    }
}

impl BindOne for String {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, self.as_str())
    }
}

impl BindOne for &String {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, self.as_str())
    }
}

impl BindOne for Cow<'_, str> {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, self.as_ref())
    }
}

impl BindOne for &[u8] {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, *self)
    }
}

impl BindOne for Vec<u8> {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, self.as_slice())
    }
}

impl BindOne for &Vec<u8> {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        stmt.raw_bind_parameter(idx, self.as_slice())
    }
}

impl BindOne for Value {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        self.into_param().bind_at(stmt, idx)
    }
}

impl BindOne for &Value {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        (*self).into_param().bind_at(stmt, idx)
    }
}

impl BindOne for Param<'_> {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        self.bind_at(stmt, idx)
    }
}

impl<T: BindOne> BindOne for Option<T> {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        match self {
            Some(v) => v.bind_one(stmt, idx),
            None => stmt.raw_bind_parameter(idx, rusqlite::types::Null),
        }
    }
}

impl<T: BindOne> BindOne for &Option<T> {
    fn bind_one(&self, stmt: &mut rusqlite::Statement<'_>, idx: usize) -> Result<()> {
        match self {
            Some(v) => v.bind_one(stmt, idx),
            None => stmt.raw_bind_parameter(idx, rusqlite::types::Null),
        }
    }
}

macro_rules! impl_tuple_params {
    ($(($($idx:tt : $T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: BindOne),+> IntoParams for ($($T,)+) {
                fn bind(&self, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
                    let count = stmt.parameter_count();
                    $(
                        let pos = $idx + 1;
                        if pos <= count {
                            self.$idx.bind_one(stmt, pos)?;
                        }
                    )+
                    Ok(())
                }
            }
        )+
    };
}

impl_tuple_params!(
    (0: T0),
    (0: T0, 1: T1),
    (0: T0, 1: T1, 2: T2),
    (0: T0, 1: T1, 2: T2, 3: T3),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22, 23: T23),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22, 23: T23, 24: T24),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22, 23: T23, 24: T24, 25: T25),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22, 23: T23, 24: T24, 25: T25, 26: T26),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22, 23: T23, 24: T24, 25: T25, 26: T26, 27: T27),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7, 8: T8, 9: T9, 10: T10, 11: T11, 12: T12, 13: T13, 14: T14, 15: T15, 16: T16, 17: T17, 18: T18, 19: T19, 20: T20, 21: T21, 22: T22, 23: T23, 24: T24, 25: T25, 26: T26, 27: T27, 28: T28),
);

/// Stack-allocated positional parameter array compatible with `turso::params!`.
#[macro_export]
macro_rules! sqlite_params {
    () => {
        ()
    };
    ($($param:expr),+ $(,)?) => {
        [$($crate::sqlite::IntoParam::into_param($param)),+]
    };
}
pub(crate) use sqlite_params as params;

/// Strict value decoding matching Velvet's historical SQLite/Turso conversions.
pub trait FromSqlValue: Sized {
    fn from_value(idx: usize, value: &Value) -> Result<Self>;
}

fn type_err(idx: usize, value: &Value) -> Error {
    let found = match value {
        Value::Null => rusqlite::types::Type::Null,
        Value::Integer(_) => rusqlite::types::Type::Integer,
        Value::Real(_) => rusqlite::types::Type::Real,
        Value::Text(_) => rusqlite::types::Type::Text,
        Value::Blob(_) => rusqlite::types::Type::Blob,
    };
    Error::InvalidColumnType(idx, format!("col{idx}"), found)
}

impl FromSqlValue for Value {
    fn from_value(_idx: usize, value: &Value) -> Result<Self> {
        Ok(value.clone())
    }
}

impl FromSqlValue for i64 {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        match value {
            Value::Integer(v) => Ok(*v),
            _ => Err(type_err(idx, value)),
        }
    }
}

impl FromSqlValue for i32 {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        let v = i64::from_value(idx, value)?;
        i32::try_from(v).map_err(|_| Error::IntegralValueOutOfRange(idx, v))
    }
}

impl FromSqlValue for u32 {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        let v = i64::from_value(idx, value)?;
        u32::try_from(v).map_err(|_| Error::IntegralValueOutOfRange(idx, v))
    }
}

impl FromSqlValue for u64 {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        let v = i64::from_value(idx, value)?;
        u64::try_from(v).map_err(|_| Error::IntegralValueOutOfRange(idx, v))
    }
}

impl FromSqlValue for usize {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        let v = i64::from_value(idx, value)?;
        usize::try_from(v).map_err(|_| Error::IntegralValueOutOfRange(idx, v))
    }
}

impl FromSqlValue for f64 {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        match value {
            Value::Real(v) => Ok(*v),
            Value::Integer(v) => Ok(*v as f64),
            _ => Err(type_err(idx, value)),
        }
    }
}

impl FromSqlValue for f32 {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        Ok(f64::from_value(idx, value)? as f32)
    }
}

impl FromSqlValue for bool {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        match value {
            Value::Integer(0) => Ok(false),
            Value::Integer(1) => Ok(true),
            Value::Integer(other) => Err(Error::IntegralValueOutOfRange(idx, *other)),
            _ => Err(type_err(idx, value)),
        }
    }
}

impl FromSqlValue for String {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        match value {
            Value::Text(s) => Ok(s.clone()),
            _ => Err(type_err(idx, value)),
        }
    }
}

impl FromSqlValue for Vec<u8> {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        match value {
            Value::Blob(b) => Ok(b.clone()),
            _ => Err(type_err(idx, value)),
        }
    }
}

impl<T: FromSqlValue> FromSqlValue for Option<T> {
    fn from_value(idx: usize, value: &Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::from_value(idx, other).map(Some),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    values: Vec<Value>,
}

impl Row {
    pub(crate) fn from_rusqlite(row: &rusqlite::Row<'_>, ncols: usize) -> Result<Self> {
        let mut values = Vec::with_capacity(ncols);
        for i in 0..ncols {
            let v = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => Value::Integer(n),
                ValueRef::Real(f) => Value::Real(f),
                ValueRef::Text(bytes) => {
                    let s = std::str::from_utf8(bytes).map_err(|e| {
                        Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
                    })?;
                    Value::Text(s.to_owned())
                }
                ValueRef::Blob(b) => Value::Blob(b.to_vec()),
            };
            values.push(v);
        }
        Ok(Self { values })
    }

    pub fn column_count(&self) -> usize {
        self.values.len()
    }

    pub fn get<T: FromSqlValue>(&self, idx: usize) -> Result<T> {
        let value = self.values.get(idx).ok_or(Error::InvalidColumnIndex(idx))?;
        T::from_value(idx, value)
    }

    pub fn get_value(&self, idx: usize) -> Result<Value> {
        self.values
            .get(idx)
            .cloned()
            .ok_or(Error::InvalidColumnIndex(idx))
    }
}

/// Cursor over rows returned by a query.
#[derive(Debug)]
pub struct Rows {
    rows: std::vec::IntoIter<Row>,
}

impl Rows {
    pub async fn next(&mut self) -> Result<Option<Row>> {
        Ok(self.rows.next())
    }
}

struct ConnInner {
    // Fields drop in this order: the files are closed before the lease ends.
    conn: Mutex<rusqlite::Connection>,
    busy_timeout_ms: AtomicU64,
    /// `None` for an in-memory database.
    _lease: Option<Arc<OpenLease>>,
}

/// Thread-safe handle to a single SQLite connection.
///
/// The underlying `rusqlite::Connection` is opened with `SQLITE_OPEN_NO_MUTEX`
/// and serialized by `std::sync::Mutex`, which is never held across an `.await`.
#[derive(Clone)]
pub struct Connection {
    inner: Arc<ConnInner>,
}

/// Prepared-statement handle bound to a [`Connection`].
///
/// Statements execute through `rusqlite`'s built-in LRU statement cache when
/// `cached` is true, so preparing once and reusing across `.await` points
/// requires no borrowed lifetimes or unsafe code.
#[derive(Clone)]
pub struct Statement {
    conn: Connection,
    sql: String,
    cached: bool,
}

impl Statement {
    pub async fn execute(&mut self, params: impl IntoParams) -> Result<u64> {
        self.conn
            .execute_inner(&self.sql, params, self.cached)
            .await
    }

    pub async fn query(&mut self, params: impl IntoParams) -> Result<Rows> {
        self.conn.query_inner(&self.sql, params, self.cached).await
    }

    pub async fn query_row(&mut self, params: impl IntoParams) -> Result<Row> {
        self.conn
            .query_row_inner(&self.sql, params, self.cached)
            .await
    }
}

fn should_skip_budget(sql: &str) -> bool {
    let trimmed = sql.trim_start();
    trimmed.len() >= 6
        && (trimmed[..6].eq_ignore_ascii_case("COMMIT")
            || (trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("ROLLBACK")))
}

fn should_cache_sql(sql: &str) -> bool {
    let trimmed = sql.trim_start();
    let head = trimmed.split_whitespace().next().unwrap_or("");
    !matches!(
        head.to_ascii_uppercase().as_str(),
        "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
            | "SAVEPOINT"
            | "RELEASE"
            | "PRAGMA"
            | "CREATE"
            | "ALTER"
            | "DROP"
            | "EXPLAIN"
            | "VACUUM"
    )
}

fn is_busy_error(err: &Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

impl Connection {
    fn wrap(
        conn: rusqlite::Connection,
        cache_capacity: usize,
        lease: Option<Arc<OpenLease>>,
    ) -> Result<Self> {
        // Zero C-level busy timeout: we retry BUSY asynchronously with
        // `tokio::time::sleep` so Tokio worker threads never block in C.
        conn.busy_timeout(Duration::ZERO)?;
        conn.set_prepared_statement_cache_capacity(cache_capacity);
        Ok(Self {
            inner: Arc::new(ConnInner {
                conn: Mutex::new(conn),
                busy_timeout_ms: AtomicU64::new(0),
                _lease: lease,
            }),
        })
    }

    fn open_file(path: &Path, extra: OpenFlags) -> Result<rusqlite::Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra;
        rusqlite::Connection::open_with_flags(path, flags)
    }

    /// Open the leased database, creating it if it does not exist yet.
    pub fn create(lease: &Arc<OpenLease>, cache_capacity: usize) -> Result<Self> {
        let conn = Self::open_file(lease.path(), OpenFlags::SQLITE_OPEN_CREATE)?;
        Self::wrap(conn, cache_capacity, Some(Arc::clone(lease)))
    }

    /// Open another connection to the leased database, which must exist.
    pub fn open(lease: &Arc<OpenLease>, cache_capacity: usize) -> Result<Self> {
        let conn = Self::open_file(lease.path(), OpenFlags::empty())?;
        Self::wrap(conn, cache_capacity, Some(Arc::clone(lease)))
    }

    /// Open `path` behind the back of [`crate::VelvetDb`], as another program would.
    #[cfg(test)]
    pub fn open_raw(path: &Path) -> Result<Self> {
        let conn = Self::open_file(path, OpenFlags::SQLITE_OPEN_CREATE)?;
        Self::wrap(conn, 8, None)
    }

    pub fn open_in_memory(cache_capacity: usize) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = rusqlite::Connection::open_in_memory_with_flags(flags)?;
        Self::wrap(conn, cache_capacity, None)
    }

    /// Open a dedicated `PRAGMA main.data_version` observer connection.
    ///
    /// Opened read-write with `PRAGMA query_only = ON` so it can never mutate
    /// data, yet if it ever happens to be the final connection closing, SQLite
    /// can still perform its clean WAL checkpoint on close.
    pub fn open_stamp(lease: &Arc<OpenLease>) -> Result<Self> {
        let conn = Self::open_file(lease.path(), OpenFlags::empty())?;
        conn.busy_timeout(Duration::ZERO)?;
        conn.execute_batch(
            "PRAGMA query_only = ON;
             PRAGMA foreign_keys = ON;
             PRAGMA cache_size = -64;
             PRAGMA mmap_size = 0;",
        )?;
        Self::wrap(conn, 4, Some(Arc::clone(lease)))
    }

    pub fn busy_timeout(&self, timeout: Duration) -> Result<()> {
        self.inner.busy_timeout_ms.store(
            u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        Ok(())
    }

    pub fn is_autocommit(&self) -> bool {
        self.inner
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_autocommit()
    }

    /// Synchronously roll back any active transaction (used in `Drop` guards).
    pub fn rollback_sync(&self) -> Result<()> {
        let conn = self.inner.conn.lock().unwrap_or_else(|e| e.into_inner());
        if !conn.is_autocommit() {
            conn.execute_batch("ROLLBACK")?;
        }
        Ok(())
    }

    /// Synchronously read `PRAGMA main.data_version` (used by `SearchCache`).
    pub fn data_version_sync(&self) -> Result<i64> {
        let conn = self.inner.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached("PRAGMA main.data_version")?;
        stmt.query_row([], |row| row.get::<_, i64>(0))
    }

    /// Run a best-effort `PASSIVE` WAL checkpoint (never blocks readers).
    pub fn checkpoint_passive_sync(&self) -> Result<()> {
        let conn = self.inner.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare("PRAGMA wal_checkpoint(PASSIVE)")?;
        let mut rows = stmt.raw_query();
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// Execute a closure with async BUSY retry when the connection is in
    /// autocommit mode (covering `BEGIN IMMEDIATE` and single-statement writes).
    async fn run_with_retry<T>(
        &self,
        skip_budget: bool,
        mut op: impl FnMut(&rusqlite::Connection) -> Result<T>,
    ) -> Result<T> {
        if !skip_budget {
            tokio::task::consume_budget().await;
        }
        let timeout_ms = self.inner.busy_timeout_ms.load(Ordering::Relaxed);
        let deadline = (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms));
        let mut backoff_ms = 1u64;
        loop {
            let (result, retryable) = {
                let conn = self.inner.conn.lock().unwrap_or_else(|e| e.into_inner());
                let was_autocommit = conn.is_autocommit();
                let res = op(&conn);
                let can_retry = was_autocommit
                    && conn.is_autocommit()
                    && res.as_ref().is_err_and(is_busy_error);
                (res, can_retry)
            };
            if !retryable {
                return result;
            }
            let Some(deadline) = deadline else {
                return result;
            };
            let now = Instant::now();
            if now >= deadline {
                return result;
            }
            let remaining = deadline.saturating_duration_since(now);
            let sleep_for = Duration::from_millis(backoff_ms).min(remaining);
            tokio::time::sleep(sleep_for).await;
            backoff_ms = (backoff_ms * 2).min(25);
        }
    }

    pub async fn prepare_cached(&self, sql: impl AsRef<str>) -> Result<Statement> {
        let sql = sql.as_ref().to_owned();
        let cached = should_cache_sql(&sql);
        self.run_with_retry(false, |conn| {
            if cached {
                let _ = conn.prepare_cached(&sql)?;
            } else {
                let _ = conn.prepare(&sql)?;
            }
            Ok(())
        })
        .await?;
        Ok(Statement {
            conn: self.clone(),
            sql,
            cached,
        })
    }

    pub async fn prepare(&self, sql: impl AsRef<str>) -> Result<Statement> {
        let sql = sql.as_ref().to_owned();
        self.run_with_retry(false, |conn| {
            let _ = conn.prepare(&sql)?;
            Ok(())
        })
        .await?;
        Ok(Statement {
            conn: self.clone(),
            sql,
            cached: false,
        })
    }

    pub async fn execute(&self, sql: impl AsRef<str>, params: impl IntoParams) -> Result<u64> {
        let sql = sql.as_ref();
        self.execute_inner(sql, params, should_cache_sql(sql)).await
    }

    async fn execute_inner(&self, sql: &str, params: impl IntoParams, cached: bool) -> Result<u64> {
        let skip_budget = should_skip_budget(sql);
        self.run_with_retry(skip_budget, |conn| {
            if cached {
                let mut stmt = conn.prepare_cached(sql)?;
                exec_stmt(&mut stmt, &params)
            } else {
                let mut stmt = conn.prepare(sql)?;
                exec_stmt(&mut stmt, &params)
            }
        })
        .await
    }

    pub async fn execute_batch(&self, sql: impl AsRef<str>) -> Result<()> {
        let sql = sql.as_ref();
        let skip_budget = should_skip_budget(sql);
        self.run_with_retry(skip_budget, |conn| conn.execute_batch(sql))
            .await
    }

    pub async fn query(&self, sql: impl AsRef<str>, params: impl IntoParams) -> Result<Rows> {
        let sql = sql.as_ref();
        self.query_inner(sql, params, should_cache_sql(sql)).await
    }

    async fn query_inner(&self, sql: &str, params: impl IntoParams, cached: bool) -> Result<Rows> {
        self.run_with_retry(false, |conn| {
            let mut out = Vec::new();
            if cached {
                let mut stmt = conn.prepare_cached(sql)?;
                collect_rows(&mut stmt, &params, &mut out)?;
            } else {
                let mut stmt = conn.prepare(sql)?;
                collect_rows(&mut stmt, &params, &mut out)?;
            }
            Ok(Rows {
                rows: out.into_iter(),
            })
        })
        .await
    }

    async fn query_row_inner(
        &self,
        sql: &str,
        params: impl IntoParams,
        cached: bool,
    ) -> Result<Row> {
        self.run_with_retry(false, |conn| {
            if cached {
                let mut stmt = conn.prepare_cached(sql)?;
                fetch_one_row(&mut stmt, &params)
            } else {
                let mut stmt = conn.prepare(sql)?;
                fetch_one_row(&mut stmt, &params)
            }
        })
        .await
    }

    /// Stream rows directly from SQLite without materializing a `Vec<Row>`.
    pub async fn for_each<F>(
        &self,
        sql: impl AsRef<str>,
        params: impl IntoParams,
        mut f: F,
    ) -> AnyResult<()>
    where
        F: FnMut(&rusqlite::Row<'_>) -> AnyResult<()>,
    {
        self.try_for_each(sql, params, |row| f(row).map(ControlFlow::Continue))
            .await
    }

    /// [`Self::for_each`] until `f` breaks. No later row is stepped to.
    pub async fn try_for_each<F>(
        &self,
        sql: impl AsRef<str>,
        params: impl IntoParams,
        mut f: F,
    ) -> AnyResult<()>
    where
        F: FnMut(&rusqlite::Row<'_>) -> AnyResult<ControlFlow<()>>,
    {
        let sql = sql.as_ref();
        let cached = should_cache_sql(sql);
        let mut callback_err: Option<anyhow::Error> = None;
        let mut delivered_any = false;
        let sql_res = self
            .run_with_retry(false, |conn| {
                let mut run = |stmt: &mut rusqlite::Statement<'_>| -> Result<()> {
                    stmt.clear_bindings();
                    params.bind(stmt)?;
                    let mut rows = stmt.raw_query();
                    loop {
                        match rows.next() {
                            Ok(Some(row)) => {
                                delivered_any = true;
                                match f(row) {
                                    Ok(ControlFlow::Continue(())) => {}
                                    Ok(ControlFlow::Break(())) => return Ok(()),
                                    Err(err) => {
                                        callback_err = Some(err);
                                        return Ok(());
                                    }
                                }
                            }
                            Ok(None) => return Ok(()),
                            Err(err) if delivered_any => {
                                // Never retry or replay rows after any row has
                                // been delivered; surface the original error
                                // immediately without entering BUSY backoff.
                                callback_err = Some(err.into());
                                return Ok(());
                            }
                            Err(err) => return Err(err),
                        }
                    }
                };
                if cached {
                    let mut stmt = conn.prepare_cached(sql)?;
                    run(&mut stmt)
                } else {
                    let mut stmt = conn.prepare(sql)?;
                    run(&mut stmt)
                }
            })
            .await;
        if let Some(err) = callback_err {
            return Err(err);
        }
        sql_res?;
        Ok(())
    }
}

fn exec_stmt(stmt: &mut rusqlite::Statement<'_>, params: &impl IntoParams) -> Result<u64> {
    stmt.clear_bindings();
    params.bind(stmt)?;
    if stmt.column_count() > 0 {
        let mut rows = stmt.raw_query();
        while rows.next()?.is_some() {}
        Ok(0)
    } else {
        Ok(stmt.raw_execute()? as u64)
    }
}

fn collect_rows(
    stmt: &mut rusqlite::Statement<'_>,
    params: &impl IntoParams,
    out: &mut Vec<Row>,
) -> Result<()> {
    stmt.clear_bindings();
    params.bind(stmt)?;
    let ncols = stmt.column_count();
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        out.push(Row::from_rusqlite(row, ncols)?);
    }
    Ok(())
}

fn fetch_one_row(stmt: &mut rusqlite::Statement<'_>, params: &impl IntoParams) -> Result<Row> {
    stmt.clear_bindings();
    params.bind(stmt)?;
    let ncols = stmt.column_count();
    let mut rows = stmt.raw_query();
    let row = rows.next()?.ok_or(Error::QueryReturnedNoRows)?;
    Row::from_rusqlite(row, ncols)
}
