//! Tracker import/export, ownership and program rules.
//!
//! Java counterpart: dhis-tracker (org.hisp.dhis.tracker)
//!
//! So far what all exports share: the `fields` parameter ([`fields`]), the JSON it filters
//! ([`view`]) and geometries ([`geometry`]).

pub mod fields;
pub mod geometry;
pub mod view;
