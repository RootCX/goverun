//! Only an explicitly selectable key may leave Core. Record versions bind
//! the projection, its authority and the last tracked change (including ABA).
use super::*;
use crate::{data_types, manifest::quote_ident as q};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordRef {
    /// Canonical UUID or integer string. Never send a rounded JSON number.
    pub id: String,
    /// Opaque version returned by the source operation on this connection.
    pub version: String,
}

impl RecordRef {
    pub(crate) fn valid(&self) -> bool {
        self.version.len() == 64
            && self
                .version
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            && (self
                .id
                .parse::<Uuid>()
                .is_ok_and(|id| id.to_string() == self.id)
                || self
                    .id
                    .parse::<i64>()
                    .is_ok_and(|id| id.to_string() == self.id))
    }
}

impl Target {
    // Each operation (including a write's source read) gets a separate
    // delegated context. Broad collection permissions cannot bypass .own.
    pub(super) async fn restrict<'p>(
        &self,
        tx: Transaction<'p, Postgres>,
        rule: &Operation,
        action: &str,
        subject: Uuid,
        trace: Uuid,
    ) -> Result<Transaction<'p, Postgres>> {
        let state = ContextState {
            user_id: Some(subject),
            is_delegated: true,
            effective_perms: vec![rule.own_key(action), rule.invoke()],
            ..Default::default()
        };
        Ok(DataAccess::app(
            &rule.app_id,
            &state,
            &format!("mcp:{trace}"),
            TIMEOUT_INTERACTIVE_MS,
        )
        .audited(Audit {
            actor: Some(subject),
            delegator: None,
        })
        .for_delegated_collection(&rule.entity, action, &self.types)
        .restrict(tx)
        .await?)
    }

    pub(super) async fn read<'p>(
        &self,
        mut tx: Transaction<'p, Postgres>,
        rule: &Operation,
        grant: &Grant,
        record: Option<&RecordRef>,
        audit: &mut Evidence,
    ) -> Result<(Transaction<'p, Postgres>, Value)> {
        if record.is_some_and(|r| !rule.record_selection || !r.valid()) {
            return Err(Denied);
        }
        let subject = grant.identity.user_id;
        audit.details["projection"] = json!(rule.fields);
        if let Some(max_rows) = rule.max_rows {
            audit.details["max_rows"] = json!(max_rows);
        }
        if self.mapping.is_some() {
            audit.details["mapped"] = json!(true);
            sqlx::query("SELECT set_config('rootcx.mcp_mapping',$1,true)")
                .bind(format!("{}:{subject}", rule.app_id))
                .execute(&mut *tx)
                .await?;
        }
        if rule.record_selection {
            lock_tracked(&mut tx, rule).await?;
        }
        tx = self
            .restrict(tx, rule, "read", subject, audit.trace)
            .await?;
        let (ids, mut data) = self.select(&mut tx, rule, subject, record).await?;
        restore_core(&mut tx).await?;
        if rule.record_selection {
            let versions: HashMap<String, i64> = sqlx::query_as(
                "SELECT record_id,max(id) FROM rootcx_system.audit_log
                 WHERE table_schema=$1 AND table_name=$2 AND record_id=ANY($3) GROUP BY record_id",
            )
            .bind(&rule.app_id)
            .bind(&rule.entity)
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
            let context = Sha256::digest(
                serde_json::to_vec(&(
                    grant.id,
                    subject,
                    self.mapping,
                    rule,
                    self.installation,
                    &self.binding,
                ))
                .map_err(|_| Denied)?,
            );
            for row in &mut data {
                let id = row["id"].as_str().ok_or(Denied)?.to_owned();
                let change = versions.get(&id).copied().unwrap_or_default();
                let version = hex::encode(
                    Sha256::new()
                        .chain_update(context)
                        .chain_update(change.to_be_bytes())
                        .chain_update(row.to_string())
                        .finalize(),
                );
                let reference = RecordRef { id, version };
                if !reference.valid() || record.is_some_and(|r| *r != reference) {
                    return Err(Denied);
                }
                if record.is_none() {
                    *row = json!({"record": reference, "values":row.take()});
                }
            }
        }
        let rows = Value::Array(data);
        if rows.to_string().len() > 4 * 1024 * 1024 {
            return Err(Denied);
        }
        // Capture keys from the same authorized snapshot without expanding
        // the fields returned to the assistant or recording business values.
        audit.details["row_count"] = json!(ids.len());
        audit.details["record_ids"] = json!(ids);
        Ok((tx, rows))
    }

    async fn select(
        &self,
        db: &mut PgConnection,
        rule: &Operation,
        subject: Uuid,
        record: Option<&RecordRef>,
    ) -> Result<(Vec<String>, Vec<Value>)> {
        // Generic collection filters treat numeric IDs as floats. Compare
        // native UUIDs and mapped integer keys without precision loss.
        let mut fields = self.types.clone();
        fields.retain(|name, _| rule.fields.contains(name));
        let projection = data_types::row_json("t", &fields);
        let projection = if (rule.record_selection || rule.mapped) && fields.contains_key("id") {
            format!("({projection}) || jsonb_build_object('id',t.id::text)")
        } else {
            projection
        };
        let owner_type = match (&self.types[&self.owner].field_type, self.mapping) {
            (data_types::FieldType::Number, Some(_)) => "bigint",
            (data_types::FieldType::Text, None) => "text",
            (data_types::FieldType::Uuid | data_types::FieldType::EntityLink, None) => "uuid",
            _ => return Err(Denied),
        };
        let key_type = if self
            .entity
            .fields
            .iter()
            .any(|f| f.name == "id" && f.field_type == "number")
        {
            "bigint"
        } else {
            "uuid"
        };
        let limit = if record.is_some() {
            1
        } else {
            usize::from(rule.max_rows.unwrap_or(10_000))
        };
        let order = if rule.record_selection || rule.mapped {
            "t.id".to_owned()
        } else {
            format!("t.{} DESC, t.id", q(rule.fields.first().ok_or(Denied)?))
        };
        let sql = format!(
            "SELECT t.id::text, {projection} FROM ONLY {}.{} t WHERE t.{}=$1::text::{owner_type}
             AND ($2::text IS NULL OR t.id=$2::text::{key_type}) ORDER BY {order} LIMIT {}",
            q(&rule.app_id),
            q(&rule.entity),
            q(&self.owner),
            limit + 1
        );
        let rows: Vec<(String, Value)> = sqlx::query_as(&sql)
            .bind(
                self.mapping
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| subject.to_string()),
            )
            .bind(record.map(|r| &r.id))
            .fetch_all(db)
            .await?;
        if rows.len() > limit || record.is_some() && rows.len() != 1 {
            return Err(Denied);
        }
        Ok(rows.into_iter().unzip())
    }
}

// FOR SHARE on a row requires UPDATE authority, deliberately unavailable
// on read-only sources. Hold a shared table lock through the decision instead.
// Core only acquires the lock and reads catalog metadata. All app values
// are selected under RLS, and a busy writer causes an immediate denial.
async fn lock_tracked(db: &mut PgConnection, rule: &Operation) -> Result<()> {
    let table = format!("{}.{}", q(&rule.app_id), q(&rule.entity));
    sqlx::query(&format!("LOCK TABLE {table} IN SHARE MODE NOWAIT"))
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "SELECT 1 FROM pg_catalog.pg_trigger t
        JOIN pg_catalog.pg_class c ON c.oid=t.tgrelid
        WHERE c.oid=$1::regclass AND c.relkind='r' AND c.relrowsecurity AND c.relforcerowsecurity
          AND t.tgfoid='rootcx_system.audit_trigger_fn()'::regprocedure
          AND t.tgenabled IN ('O','A') AND t.tgtype=29 AND t.tgqual IS NULL
          AND t.tgattr=''::int2vector AND EXISTS (
            SELECT FROM pg_catalog.pg_index i JOIN pg_catalog.pg_attribute a
             ON a.attrelid=i.indrelid AND a.attnum=i.indkey[0]
             WHERE i.indrelid=c.oid AND i.indisprimary AND i.indnkeyatts=1 AND a.attname='id')",
    )
    .bind(table)
    .fetch_one(db)
    .await?;
    Ok(())
}
