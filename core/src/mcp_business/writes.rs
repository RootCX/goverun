use super::{Call, Denied, ExpiringIdentity, Grant, Operation, Result, locked_permissions};
use crate::{
    data_types::{FieldType, FieldTypes},
    governance::{authority, cross_app_mutations},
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
) -> Result<()> {
    let signer = reviewer.identity.user_id;
    // Even a still-valid Core access token must have a revocable session,
    // including on federated installations.
    let session_id = reviewer.session_id.ok_or(Denied)?;
    sqlx::query(
        "SELECT u.id FROM rootcx_system.users u
         JOIN rootcx_system.sessions s ON s.user_id=u.id AND s.id=$3
         WHERE u.id=$1 AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
           AND clock_timestamp() < least(to_timestamp($2),s.expires_at)
           AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
         FOR SHARE OF u,s",
    )
    .bind(signer)
    .bind(reviewer.expires_at as f64)
    .bind(session_id)
    .fetch_one(&mut *db)
    .await?;
    crate::mcp_oauth::require_managed_issuer(db, signer)
        .await
        .map_err(|_| Denied)?;
    let perms = locked_permissions(db, signer).await?;
    if !authority::has_permission(&perms, &rule.permission("approve")) {
        return Err(Denied);
    }
    Ok(())
}

pub(super) struct Write<'a> {
    id: Uuid,
    pub values: &'a Map<String, Value>,
    decision: Option<(Uuid, bool)>,
}

pub(super) enum Transition {
    Pending,
    Create,
    Reject,
    Replay(String),
}

impl<'a> Write<'a> {
    pub fn from_call(call: &Call<'a>) -> Result<Self> {
        let write = match call {
            Call::Create(_, input) => Self {
                id: input.request_id,
                values: &input.values,
                decision: None,
            },
            Call::Decision(reviewer, d) => Self {
                id: d.request_id,
                values: &d.values,
                decision: Some((reviewer.identity.user_id, d.approve)),
            },
            _ => return Err(Denied),
        };
        if write.id.is_nil() {
            return Err(Denied);
        }
        Ok(write)
    }

    pub async fn reserve(
        &self,
        db: &mut PgConnection,
        grant: &Grant,
        rule: &Operation,
        installation: Uuid,
        manifest: &Value,
    ) -> Result<Transition> {
        let user = grant.identity.user_id;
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
            manifest,
            ordered,
        ))
        .map_err(|_| Denied)?;
        let binding = Sha256::digest(data).to_vec();
        if self.decision.is_none() {
            let inserted = sqlx::query(
                "INSERT INTO rootcx_system.mcp_writes
                    (requester_id,request_id,mandate_id,installation_id,operation,binding,expires_at)
                 VALUES($1,$2,$3,$4,$5,$6,least(to_timestamp($7),clock_timestamp()+interval '15 minutes'))
                 ON CONFLICT DO NOTHING",
            ).bind(user).bind(self.id).bind(grant.id).bind(installation).bind(&rule.operation)
                .bind(&binding).bind(grant.expires_at as f64).execute(&mut *db).await?;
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
        row["id"]
            .as_str()
            .ok_or(Denied)?
            .parse()
            .map_err(|_| Denied)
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
