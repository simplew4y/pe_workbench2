//! The cached Hyper server uses only From<SystemTime> and Display for its Date header.
use chrono::{DateTime, Utc};
use std::{fmt, time::SystemTime};
pub struct HttpDate(DateTime<Utc>);
impl From<SystemTime> for HttpDate {
    fn from(t: SystemTime) -> Self {
        Self(t.into())
    }
}
impl fmt::Display for HttpDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%a, %d %b %Y %H:%M:%S GMT"))
    }
}
