use super::{Call, Denied, ExpiringIdentity, Grant, Operation, RecordRef, Result, Target};
use crate::{
    data_types::{FieldType, FieldTypes},
    governance::{authority, collection_reads, cross_app_mutations},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

// PostgreSQL may normalize a value (e.g. decimal scale or time zone), but
// a cast that rounds an integer or a trigger that rewrites an approved
// amount must not leave the ledger attesting to a different effect.
fn same_value(ty: &FieldType, expected: &Value, actual: &Value) -> bool {
    fn equal<T: std::str::FromStr + PartialEq>(a: &str, b: &str) -> bool {
        matches!((a.parse::<T>(), b.parse::<T>()), (Ok(a), Ok(b)) if a == b)
    }
    if expected == actual {
        return true;
    }
    if let (FieldType::Number, Value::Number(a), Value::Number(b)) = (ty, expected, actual) {
        return equal::<sqlx::types::BigDecimal>(&a.to_string(), &b.to_string());
    }
    let (Some(a), Some(b)) = (expected.as_str(), actual.as_str()) else {
        return false;
    };
    match ty {
        FieldType::Decimal(_) => equal::<sqlx::types::BigDecimal>(a, b),
        FieldType::Timestamp => equal::<chrono::DateTime<chrono::Utc>>(a, b),
        FieldType::Date => equal::<chrono::NaiveDate>(a, b),
        FieldType::Uuid => equal::<Uuid>(a, b),
        _ => false,
    }
}

pub(super) async fn reviewer(
    db: &mut PgConnection,
    reviewer: &ExpiringIdentity,
    rule: &Operation,
    review: bool,
) -> Result<()> {
    let perms = crate::mcp_oauth::human_permissions(db, reviewer)
        .await
        .map_err(|_| Denied)?;
    if !authority::has_permission(&perms, &rule.permission("approve"))
        || (review || rule.source_operation.is_some())
            && !authority::has_permission(&perms, &rule.permission("review"))
    {
        return Err(Denied);
    }
    Ok(())
}

pub(super) struct Write<'a> {
    pub id: Uuid,
    pub values: &'a Map<String, Value>,
    pub record: Option<&'a RecordRef>,
    delegation: Option<&'a super::Submission>,
    decision: Option<(Uuid, Option<bool>)>,
}

pub(super) enum Transition {
    Pending,
    Review,
    Create,
    Reject,
    Replay(String),
}

impl<'a> Write<'a> {
    pub fn from_call(call: &Call<'a>) -> Result<Self> {
        let write = match call {
            Call::Create(_, input, delegation) => Self {
                delegation: *delegation,
                id: input.request_id,
                values: &input.values,
                record: input.record.as_ref(),
                decision: None,
            },
            Call::Decision(reviewer, d) => Self {
                delegation: None,
                id: d.request_id,
                values: &d.values,
                record: d.record.as_ref(),
                decision: Some((reviewer.identity.user_id, d.approve)),
            },
            _ => return Err(Denied),
        };
        if write.id.is_nil() || write.record.is_some_and(|r| !r.valid()) {
            return Err(Denied);
        }
        Ok(write)
    }

    // A linked request may add approved input fields, but a value that
    // also appears in the source projection cannot be silently replaced.
    pub fn check_source(&self, types: &FieldTypes, source: &Value) -> Result<()> {
        for (name, value) in self.values {
            if let Some(actual) = source.get(name)
                && !same_value(&types.get(name).ok_or(Denied)?.field_type, value, actual)
            {
                return Err(Denied);
            }
        }
        Ok(())
    }

    pub async fn reserve(
        &self,
        db: &mut PgConnection,
        grant: &Grant,
        rule: &Operation,
        target: &Target,
        source: Option<&Operation>,
    ) -> Result<Transition> {
        let user = grant.identity.user_id;
        let installation = target.installation;
        // Exact parameter equality, independent of JSON object key order. No
        // raw values are retained in the ledger or business decision evidence.
        let ordered: std::collections::BTreeMap<_, _> = self.values.iter().collect();
        let data = serde_json::to_vec(&(
            grant.id,
            user,
            &grant.client_id,
            self.id,
            rule,
            installation,
            &target.binding,
            ordered,
        ))
        .map_err(|_| Denied)?;
        let mut digest = Sha256::new().chain_update(data);
        if let Some(record) = self.record {
            digest.update(serde_json::to_vec(&(source, record)).map_err(|_| Denied)?);
        }
        let binding = digest.finalize().to_vec();
        if self.decision.is_none() {
            let inserted = sqlx::query(
                "INSERT INTO rootcx_system.mcp_writes
                    (requester_id,request_id,mandate_id,installation_id,operation,binding,expires_at,
                     source_operation,source_entity,source_record,source_version,effect_entity,delegation)
                 VALUES($1,$2,$3,$4,$5,$6,least(to_timestamp($7),clock_timestamp()+interval '15 minutes'),
                        $8,$9,$10,$11,$12,$13)
                 ON CONFLICT DO NOTHING",
            ).bind(user).bind(self.id).bind(grant.id).bind(installation).bind(&rule.operation)
                .bind(&binding).bind(grant.expires_at as f64)
                .bind(&rule.source_operation).bind(source.map(|s| &s.entity))
                .bind(self.record.map(|r| &r.id)).bind(self.record.map(|r| &r.version))
                .bind(source.map(|_| &rule.entity))
                .bind(self.delegation.map(sqlx::types::Json)).execute(&mut *db).await?;
            if inserted.rows_affected() == 1 {
                return Ok(if rule.approval_required {
                    Transition::Pending
                } else {
                    Transition::Create
                });
            }
        }
        // A separate READ COMMITTED statement sees a competing request once
        // its insert commits. The decision lock lasts through the data write.
        let (status, signer): (String, Option<Uuid>) = sqlx::query_as(
            "SELECT status,decided_by FROM rootcx_system.mcp_writes
             WHERE requester_id=$1 AND request_id=$2 AND mandate_id=$3 AND binding=$4
               AND (status<>'pending' OR expires_at>clock_timestamp()) FOR UPDATE",
        )
        .bind(user)
        .bind(self.id)
        .bind(grant.id)
        .bind(binding)
        .fetch_one(db)
        .await?;
        if let Some((reviewer, allowed)) = self.decision {
            let Some(allowed) = allowed else {
                return (status == "pending" && source.is_some())
                    .then_some(Transition::Review)
                    .ok_or(Denied);
            };
            if status == "pending" {
                return Ok(if allowed {
                    Transition::Create
                } else {
                    Transition::Reject
                });
            }
            if signer != Some(reviewer) || allowed != (status == "created") {
                return Err(Denied);
            }
        }
        Ok(Transition::Replay(status))
    }

    pub async fn insert(
        &self,
        db: &mut PgConnection,
        rule: &Operation,
        types: &FieldTypes,
        owner: String,
        user: Uuid,
    ) -> Result<Uuid> {
        let mut data = self.values.clone();
        data.insert(owner.clone(), json!(user));
        // Even internal RETURNING sees only this operation's inputs and ID.
        let mut columns = types.clone();
        columns.retain(|name, _| name == "id" || data.contains_key(name));
        let row = cross_app_mutations::execute(
            db,
            &columns,
            &rule.app_id,
            &rule.entity,
            "create",
            Value::Object(data),
            None,
        )
        .await
        .map_err(|_| Denied)?;
        if row[&owner] != json!(user)
            || self.values.iter().any(|(name, value)| {
                types
                    .get(name)
                    .is_none_or(|field| !same_value(&field.field_type, value, &row[name]))
            })
        {
            return Err(Denied);
        }
        let effect = row["id"]
            .as_str()
            .ok_or(Denied)?
            .parse::<Uuid>()
            .map_err(|_| Denied)?;
        if rule.approval_required {
            // RETURNING precedes AFTER triggers. Confirm the final projected
            // values using the same scoped mutation context before attesting.
            sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
                .execute(&mut *db)
                .await?;
            let projection = columns.keys().cloned().collect::<Vec<_>>();
            let persisted = collection_reads::published(
                db,
                &columns,
                &rule.app_id,
                &rule.entity,
                &projection,
                &json!({"id":effect,(owner):user}),
                &json!({}),
                &Map::new(),
                collection_reads::PublicationRead::One,
            )
            .await
            .map_err(|_| Denied)?;
            if persisted != row {
                return Err(Denied);
            }
        }
        Ok(effect)
    }

    pub async fn finish(
        &self,
        db: &mut PgConnection,
        grant: &Grant,
        transition: &Transition,
        effect: Option<Uuid>,
    ) -> Result<(Value, &'static str)> {
        let (status, event) = match transition {
            Transition::Pending => ("pending", "pending"),
            Transition::Review => ("pending", "reviewed"),
            Transition::Replay(status) => (status.as_str(), "replay"),
            Transition::Create => ("created", "created"),
            Transition::Reject => ("rejected", "rejected"),
        };
        if matches!(transition, Transition::Create | Transition::Reject) {
            sqlx::query(
                "UPDATE rootcx_system.mcp_writes
                 SET status=$4,decided_by=$5,decided_at=clock_timestamp(),effect_id=$6
                 WHERE requester_id=$1 AND request_id=$2 AND mandate_id=$3
                    AND status='pending' AND expires_at>clock_timestamp() RETURNING request_id",
            )
            .bind(grant.identity.user_id)
            .bind(self.id)
            .bind(grant.id)
            .bind(status)
            .bind(self.decision.map(|d| d.0))
            .bind(effect)
            .fetch_one(db)
            .await?;
        }
        Ok((
            json!({"requestId":self.id,"mandateId":grant.id,"status":status}),
            event,
        ))
    }
}
