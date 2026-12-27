//! Taking back an operation whose work never began.

use platform_persistence::PersistenceError;
use sqlx::PgPool;
use uuid::Uuid;

use crate::OperationError;

/// Delete an operation that no service took, as if the request had not come. Its idempotency key is free
/// again, or leads to `instead` when the same work runs already under that operation. `false` when the
/// owner has no operation `instead`.
///
/// # Errors
///
/// [`OperationError::Persistence`] if a statement fails; nothing is changed then.
pub async fn withdraw(
    pool: &PgPool,
    operation_id: Uuid,
    instead: Option<Uuid>,
) -> Result<bool, OperationError> {
    let mut transaction = pool.begin().await.map_err(PersistenceError::Query)?;
    let led = match instead {
        None => true,
        Some(instead) => {
            sqlx::query(
                "update operations.idempotency_records set operation_id = $2
                  where operation_id = $1
                    and exists (select from operations.operations o
                                 where o.operation_id = $2
                                   and o.owner_user_id = idempotency_records.owner_user_id)",
            )
            .bind(operation_id)
            .bind(instead)
            .execute(&mut *transaction)
            .await
            .map_err(PersistenceError::Query)?
            .rows_affected()
                == 1
        }
    };
    sqlx::query("delete from operations.operations where operation_id = $1")
        .bind(operation_id)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
    transaction
        .commit()
        .await
        .map_err(PersistenceError::Query)?;
    Ok(led)
}
