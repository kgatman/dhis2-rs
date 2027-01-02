//! Analytics table generation and query engine (Postgres, ClickHouse, Doris dialects).
//!
//! Java counterpart: dhis-services/dhis-service-analytics (org.hisp.dhis.analytics)
//!
//! Queries of aggregate data so far; the tables are Java's.

pub mod period;
pub mod query;
pub mod value;
