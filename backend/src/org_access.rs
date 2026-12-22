use sqlx::PgPool;

pub async fn is_suspended(pool: &PgPool, user_id: &str, org_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM org_member_suspensions WHERE user_id = $1 AND org_id = $2)",
    )
    .bind(user_id)
    .bind(org_id)
    .fetch_one(pool)
    .await
}

pub async fn retain_active_orgs(
    pool: &PgPool,
    user_id: &str,
    org_ids: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let suspended: Vec<String> =
        sqlx::query_scalar("SELECT org_id FROM org_member_suspensions WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(pool)
            .await?;
    org_ids.retain(|id| !suspended.contains(id));
    Ok(())
}

pub async fn active_recipients(pool: &PgPool, org_id: &str, user_ids: Vec<String>) -> Vec<String> {
    if user_ids.is_empty() {
        return user_ids;
    }
    match sqlx::query_scalar(
        "SELECT recipient FROM unnest($2::text[]) AS recipient
         WHERE NOT EXISTS (SELECT 1 FROM org_member_suspensions s WHERE s.org_id = $1 AND s.user_id = recipient)",
    ).bind(org_id).bind(user_ids).fetch_all(pool).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!(error = %e, "Notification suspension lookup failed");
            Vec::new()
        }
    }
}

/// Already-open responses must not keep emitting private data after suspension.
/// The interval also closes idle streams, while the check before each emission
/// prevents data from being sent during that interval.
pub fn guard_stream<T: Send + 'static>(
    pool: PgPool,
    user_id: String,
    org_ids: Vec<String>,
    stream: impl futures::Stream<Item = T> + Send + 'static,
) -> impl futures::Stream<Item = T> {
    async_stream::stream! {
        futures::pin_mut!(stream);
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if !stream_access_active(&pool, &user_id, &org_ids).await { break; }
                }
                item = futures::StreamExt::next(&mut stream) => {
                    let Some(item) = item else { break; };
                    if !stream_access_active(&pool, &user_id, &org_ids).await { break; }
                    yield item;
                }
            }
        }
    }
}

pub async fn stream_access_active(pool: &PgPool, user_id: &str, org_ids: &[String]) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT NOT EXISTS (SELECT 1 FROM org_member_suspensions WHERE user_id = $1 AND org_id = ANY($2))",
    ).bind(user_id).bind(org_ids).fetch_one(pool).await.unwrap_or(false)
}
