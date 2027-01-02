//! Data values, data value sets (JSON/XML/CSV/ADX), complete registrations, approval, locking.
//!
//! Java counterpart: dhis-services/dhis-service-dxf2 (org.hisp.dhis.dxf2.datavalueset), dhis-service-core (org.hisp.dhis.datavalue, org.hisp.dhis.dataapproval)
//!
//! So far the entry of data values. See `PORT_STATUS.md` for what is Java's.

pub mod data_entry;
pub mod period;
pub mod value_type;
