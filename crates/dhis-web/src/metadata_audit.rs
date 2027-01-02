//! Metadata audits (`dhis-support-artemis`, `dhis-service-audit-consumer`): who created, changed or
//! deleted an object, and its state. Java sends them through its embedded broker to
//! `MetadataAuditConsumer`, which writes a line to `logs/dhis-audit.log` and a row to the table
//! `audit`, as configured. Rust writes both itself (ADR 0012).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use dhis_aggregate::data_entry::Value;
use dhis_config::{ConfigurationKey as K, DhisConfigurationProvider};
use dhis_core_model::java::{json, time};
use sqlx::PgConnection;

/// `AuditType`, as far as metadata is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditType {
    Create,
    Update,
    Delete,
}

impl AuditType {
    fn name(self) -> &'static str {
        match self {
            AuditType::Create => "CREATE",
            AuditType::Update => "UPDATE",
            AuditType::Delete => "DELETE",
        }
    }
}

/// Where the audits of one type of write go.
#[derive(Debug, PartialEq, Eq)]
pub struct Sinks {
    log: Option<PathBuf>,
    database: bool,
}

impl Sinks {
    /// `None` if Java would not audit it; an error says why only Java can.
    pub fn of(
        config: &DhisConfigurationProvider,
        audit_type: AuditType,
    ) -> Result<Option<Self>, &'static str> {
        Self::in_matrix(config, K::AUDIT_METADATA_MATRIX, audit_type)
    }

    fn in_matrix(
        config: &DhisConfigurationProvider,
        matrix: K,
        audit_type: AuditType,
    ) -> Result<Option<Self>, &'static str> {
        if !config.is_enabled(K::AUDIT_ENABLED) {
            return Ok(None);
        }
        // AuditMatrixConfigurer: these three are the default. Java does not start with others
        // than `AuditType`s here.
        let matrix = config.get_property(matrix).unwrap_or_default();
        if !matrix.is_empty() && !matrix.split(';').any(|t| t.trim() == audit_type.name()) {
            return Ok(None);
        }
        // others may listen to a broker of its own
        if config
            .get_property(K::ARTEMIS_MODE)
            .is_some_and(|m| !m.eq_ignore_ascii_case("EMBEDDED"))
        {
            return Err("metadata audit: external broker");
        }
        let log = if config.is_enabled(K::AUDIT_LOGGER) {
            // Java creates the file when it starts. If it is not here, this is not Java's home
            // directory, or Java logs elsewhere.
            let file = config
                .home()
                .map(|home| home.join("logs/dhis-audit.log"))
                .filter(|f| std::fs::OpenOptions::new().append(true).open(f).is_ok())
                .ok_or("metadata audit: log file")?;
            Some(file)
        } else {
            None
        };
        let database = config.is_enabled(K::AUDIT_DATABASE);
        Ok((log.is_some() || database).then_some(Self { log, database }))
    }
}

/// `org.hisp.dhis.audit.Audit`.
#[derive(Debug)]
pub struct Audit<'a> {
    pub audit_type: AuditType,
    pub created_by: &'a str,
    pub klass: &'a str,
    pub uid: &'a str,
    pub code: Option<&'a str>,
    /// The fields with `@AuditAttribute`, besides `uid`.
    pub attributes: &'a [&'a str],
    /// Whether `uid` has it, as in `BaseIdentifiableObject`.
    pub uid_is_attribute: bool,
    /// `LazyAttributeValues#toObjectJson`.
    pub attribute_values: &'a str,
    /// The object's single references, by property and uid: those among `attributes` are written.
    pub references: &'a [(&'a str, String)],
    /// By field name, as JSON.
    pub data: BTreeMap<String, String>,
}

impl Audit<'_> {
    /// `AuditManager#collectAuditAttributes`, for objects without attribute values.
    fn attributes(&self) -> String {
        if self.audit_type == AuditType::Delete {
            return "{}".into();
        }
        let mut members = BTreeMap::new();
        if self.uid_is_attribute {
            members.insert("uid".to_string(), json::string_literal(self.uid));
        }
        if self.attributes.contains(&"attributeValues") {
            members.insert(
                "attributeValues".into(),
                json::string_literal(self.attribute_values),
            );
        }
        if let Some(code) = self.code.filter(|_| self.attributes.contains(&"code")) {
            members.insert("code".into(), json::string_literal(code));
        }
        for (name, uid) in self.references {
            if self.attributes.contains(name) {
                members.insert(name.to_string(), json::string_literal(uid));
            }
        }
        object(&members)
    }

    fn to_json(&self, created_at: &str) -> String {
        let code = self
            .code
            .map(|c| format!(r#""code":{},"#, json::string_literal(c)))
            .unwrap_or_default();
        format!(
            r#"{{"auditType":"{}","auditScope":"METADATA","createdAt":"{created_at}","createdBy":{},"klass":"{}","uid":{},{code}"attributes":{},"data":{}}}"#,
            self.audit_type.name(),
            json::string_literal(self.created_by),
            self.klass,
            json::string_literal(self.uid),
            self.attributes(),
            object(&self.data),
        )
    }

    /// The row, in the transaction of the write itself, so that neither is there without the other.
    pub async fn insert(&self, sinks: &Sinks, tx: &mut PgConnection) -> Result<(), sqlx::Error> {
        if !sinks.database {
            return Ok(());
        }
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(object(&self.data).as_bytes())
            .map_err(sqlx::Error::Io)?;
        let data = gzip.finish().map_err(sqlx::Error::Io)?;
        sqlx::query(
            "insert into audit (audittype, auditscope, createdat, createdby, klass, uid, code, \
             attributes, data) values ($1, 'METADATA', $2::timestamp, $3, $4, $5, $6, $7::jsonb, $8)",
        )
        .bind(self.audit_type.name())
        .bind(time::local_date_time_now())
        .bind(self.created_by)
        .bind(self.klass)
        .bind(self.uid)
        .bind(self.code)
        .bind(self.attributes())
        .bind(data)
        .execute(tx)
        .await?;
        Ok(())
    }

    /// The line in the log file, once the write is committed. Like Java's own appender it cannot
    /// undo the write: what goes wrong is only reported.
    pub fn log(&self, sinks: &Sinks) {
        let Some(file) = &sinks.log else { return };
        write_line(
            file,
            &self.line(&time::local_date_time_now(), time::now_millis()),
        );
    }

    /// `PATTERN_LAYOUT` of `Log4JLogConfigInitializer`: `* %-5p %d{ISO8601} %m (%F [%t])%n`.
    fn line(&self, created_at: &str, now: i64) -> String {
        line(&self.to_json(created_at), now)
    }
}

fn line(json: &str, now: i64) -> String {
    format!(
        "* INFO  {} {json} (AbstractAuditConsumer.java [dhis2-rust])\n",
        time::format_iso_millis(now).replace('.', ",")
    )
}

fn write_line(file: &Path, line: &str) {
    if let Err(error) = append(file, line) {
        tracing::error!(file = %file.display(), %error, audit = line.trim_end(), "audit not logged");
    }
}

/// `DataEntryAuditService`: one audit for each data value written.
#[derive(Debug)]
pub struct AggregateAudits(Option<Sinks>);

impl AggregateAudits {
    /// As for metadata: an error says why only Java can.
    pub fn configured(config: &DhisConfigurationProvider) -> Result<Self, &'static str> {
        Sinks::in_matrix(config, K::AUDIT_AGGREGATE_MATRIX, AuditType::Update).map(Self)
    }

    fn attributes(value: &Value) -> String {
        let text = |text: &str| Some(json::string_literal(text));
        let members = [
            ("dataElement", text(&value.data_element)),
            ("period", text(&value.period.iso)),
            ("source", text(&value.org_unit)),
            ("categoryOptionCombo", text(&value.category_option_combo)),
            ("attributeOptionCombo", text(&value.attribute_option_combo)),
            ("followup", value.follow_up.map(|b| b.to_string())),
            ("deleted", value.deleted.map(|b| b.to_string())),
            // Java reads the audit it has sent to itself, where an empty text is none
            (
                "value",
                (value.value.as_deref())
                    .filter(|v| !v.is_empty())
                    .and_then(text),
            ),
        ];
        let members = members.into_iter();
        object(
            &members
                .filter_map(|(name, value)| Some((name.to_string(), value?)))
                .collect(),
        )
    }

    pub async fn insert(
        &self,
        created_by: &str,
        values: &[Value],
        tx: &mut PgConnection,
    ) -> Result<(), sqlx::Error> {
        if !self.0.as_ref().is_some_and(|sinks| sinks.database) {
            return Ok(());
        }
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(b"{}").map_err(sqlx::Error::Io)?;
        sqlx::query(
            "insert into audit (audittype, auditscope, createdat, createdby, attributes, data) \
             select 'UPDATE', 'AGGREGATE', $1::timestamp, $2, a::jsonb, $3 from unnest($4::text[]) a",
        )
        .bind(time::local_date_time_now())
        .bind(created_by)
        .bind(gzip.finish().map_err(sqlx::Error::Io)?)
        .bind(values.iter().map(Self::attributes).collect::<Vec<_>>())
        .execute(tx)
        .await?;
        Ok(())
    }

    /// As `Audit::log`.
    pub fn log(&self, created_by: &str, values: &[Value]) {
        let Some(file) = self.0.as_ref().and_then(|sinks| sinks.log.as_ref()) else {
            return;
        };
        let (created_at, now) = (time::local_date_time_now(), time::now_millis());
        let lines: String = values
            .iter()
            .map(|value| {
                let json = format!(
                    r#"{{"auditType":"UPDATE","auditScope":"AGGREGATE","createdAt":"{created_at}","createdBy":{},"attributes":{},"data":{{}}}}"#,
                    json::string_literal(created_by),
                    Self::attributes(value)
                );
                line(&json, now)
            })
            .collect();
        write_line(file, &lines);
    }
}

/// One `write` to a file opened by name: Java renames the file at midnight and starts a new one.
fn append(file: &Path, line: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)?
        .write_all(line.as_bytes())
}

fn object(members: &BTreeMap<String, String>) -> String {
    let members: Vec<String> = members
        .iter()
        .map(|(k, v)| format!("{}:{v}", json::string_literal(k)))
        .collect();
    format!("{{{}}}", members.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sinks(conf: &str, log_file: bool) -> Result<Option<(bool, bool)>, &'static str> {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("dhis.conf"), conf).unwrap();
        if log_file {
            std::fs::create_dir(home.path().join("logs")).unwrap();
            std::fs::write(home.path().join("logs/dhis-audit.log"), "").unwrap();
        }
        let config = DhisConfigurationProvider::load(&dhis_config::LoadOptions::from_process(
            Some(home.path().to_str().unwrap().to_string()),
        ))
        .unwrap();
        Sinks::of(&config, AuditType::Update).map(|s| s.map(|s| (s.log.is_some(), s.database)))
    }

    #[test]
    fn configured_sinks() {
        assert_eq!(sinks("", true), Ok(Some((true, false))));
        assert_eq!(sinks("", false), Err("metadata audit: log file"));
        assert_eq!(
            sinks("audit.logger = off\naudit.database = on", false),
            Ok(Some((false, true)))
        );
        assert_eq!(sinks("audit.logger = off", false), Ok(None));
        assert_eq!(sinks("audit.metadata = DISABLED", false), Ok(None));
        assert_eq!(sinks("audit.metadata = CREATE;DELETE", false), Ok(None));
        assert_eq!(
            sinks("audit.metadata = CREATE; UPDATE", true),
            Ok(Some((true, false)))
        );
        assert_eq!(sinks("system.audit.enabled = off", false), Ok(None));
        assert_eq!(
            sinks("artemis.mode = NATIVE", true),
            Err("metadata audit: external broker")
        );
    }

    /// Compared with a line Java wrote (the order of the members inside `data` and `attributes`
    /// is that of a hash map there).
    #[test]
    fn log_line() {
        let audit = Audit {
            audit_type: AuditType::Create,
            created_by: "admin",
            klass: "org.hisp.dhis.constant.Constant",
            uid: "AudMeas0001",
            code: Some("AC"),
            attributes: &["code", "attributeValues"],
            uid_is_attribute: true,
            attribute_values: "{}",
            references: &[],
            data: BTreeMap::from([
                ("name".into(), r#""a""#.into()),
                ("value".into(), "1.0E20".into()),
            ]),
        };
        let line = audit.line("2027-01-01T06:08:58.869146199", 1_798_783_738_932);
        assert!(line.starts_with("* INFO  20"), "{line}");
        assert_eq!(line.as_bytes()[27], b',', "{line}");
        assert_eq!(
            &line[32..],
            "{\"auditType\":\"CREATE\",\"auditScope\":\"METADATA\",\"createdAt\":\"2027-01-01T06:08:58.869146199\",\
             \"createdBy\":\"admin\",\"klass\":\"org.hisp.dhis.constant.Constant\",\"uid\":\"AudMeas0001\",\"code\":\"AC\",\
             \"attributes\":{\"attributeValues\":\"{}\",\"code\":\"AC\",\"uid\":\"AudMeas0001\"},\
             \"data\":{\"name\":\"a\",\"value\":1.0E20}} (AbstractAuditConsumer.java [dhis2-rust])\n"
        );
    }
}
