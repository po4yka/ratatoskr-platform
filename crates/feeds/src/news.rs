//! The one message of a day: how many entries came, from which feeds, and which feeds stopped.

use jiff::{SignedDuration, Timestamp};
use platform_operations::Notice;
use ratatoskr_identifiers::SafeMessage;
use ratatoskr_notification_contracts::NotificationClass;
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

use crate::reading::one_line;
use crate::{FeedError, from_offset, lock_owner, to_offset};

/// How many feeds with new entries, and how many that stopped, the message names.
const NAMED_FEEDS: usize = 8;
const NAMED_STOPS: usize = 4;
/// How much of a title the message shows when there is room.
const NAME_CHARS: usize = 36;
const DAY: SignedDuration = SignedDuration::from_hours(24);

/// Tell each user the news since the last message, once a day at `hour` in UTC. It returns how many
/// messages it queued.
///
/// A user without news gets no message. When nobody ran this at the hour, the message goes out as soon as
/// it runs, and one message covers all the days that were missed. `web_origin` is the address of the web
/// client.
///
/// # Errors
///
/// [`FeedError`] if a row cannot be read or written. What was queued before the error stays.
pub async fn tell_news(
    pool: &PgPool,
    hour: i8,
    web_origin: Option<&str>,
    now: Timestamp,
) -> Result<usize, FeedError> {
    let until = last(hour, now)?;
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "select distinct f.owner_user_id
           from platform_ingest.feeds f
           join identity.users u on u.user_id = f.owner_user_id
           left join platform_ingest.feed_news n on n.owner_user_id = f.owner_user_id
          where u.status = 'active' and (n.told_until is null or n.told_until < $1)",
    )
    .bind(to_offset(until))
    .fetch_all(pool)
    .await?;
    let mut told = 0;
    for owner in owners {
        told += usize::from(tell_user(pool, owner, until, web_origin, now).await?);
    }
    Ok(told)
}

/// The last time that it was `hour`.
fn last(hour: i8, now: Timestamp) -> Result<Timestamp, FeedError> {
    let hour = SignedDuration::from_hours(hour.into());
    let since = (now.as_second() - hour.as_secs()).rem_euclid(DAY.as_secs());
    Ok(Timestamp::from_second(now.as_second() - since)?)
}

async fn tell_user(
    pool: &PgPool,
    owner: Uuid,
    until: Timestamp,
    web_origin: Option<&str>,
    now: Timestamp,
) -> Result<bool, FeedError> {
    let mut transaction = pool.begin().await?;
    // Another process waits here, and then it finds the time of this message.
    lock_owner(&mut transaction, owner).await?;
    let since: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "select told_until from platform_ingest.feed_news where owner_user_id = $1",
    )
    .bind(owner)
    .fetch_optional(&mut *transaction)
    .await?;
    let since = since.map_or(Timestamp::UNIX_EPOCH, from_offset);
    if since >= until {
        return Ok(false);
    }
    let arrived = sqlx::query(
        "select coalesce(f.own_title, f.title) as title, f.address, count(*) as entries
           from platform_ingest.feeds f join platform_ingest.feed_entries e using (feed_id)
          where f.owner_user_id = $1 and e.state <> 'known'
            and e.first_seen_at > $2 and e.first_seen_at <= $3
          group by f.feed_id order by entries desc, f.feed_id",
    )
    .bind(owner)
    .bind(to_offset(since))
    .bind(to_offset(until))
    .fetch_all(&mut *transaction)
    .await?
    .iter()
    .map(|row| Ok((name(row)?, row.try_get("entries")?)))
    .collect::<Result<Vec<(String, i64)>, FeedError>>()?;
    let stopped = sqlx::query(
        "update platform_ingest.feeds f set told_reason = paused_reason
          where owner_user_id = $1 and paused_reason in ('choosing', 'no_feed', 'gone', 'failing')
            and told_reason is distinct from paused_reason
         returning coalesce(own_title, title) as title, address, paused_reason",
    )
    .bind(owner)
    .fetch_all(&mut *transaction)
    .await?
    .iter()
    .map(|row| {
        let why = match row.try_get("paused_reason")? {
            "choosing" => "choose one of its feeds",
            "no_feed" => "no feed at its address",
            "gone" => "gone for good",
            _ => "it failed for three weeks",
        };
        Ok((name(row)?, why))
    })
    .collect::<Result<Vec<(String, &str)>, FeedError>>()?;
    sqlx::query(
        "insert into platform_ingest.feed_news (owner_user_id, told_until) values ($1, $2)
         on conflict (owner_user_id) do update set told_until = excluded.told_until",
    )
    .bind(owner)
    .bind(to_offset(until))
    .execute(&mut *transaction)
    .await?;
    let news = !arrived.is_empty() || !stopped.is_empty();
    if news {
        let (title, message) = text(&arrived, &stopped, web_origin);
        let notice = Notice {
            recipient: owner,
            class: NotificationClass::WatchTriggered,
            title,
            message,
            operation: None,
        };
        platform_operations::raise(&mut transaction, notice, now).await?;
    }
    transaction.commit().await?;
    Ok(news)
}

/// The title of a feed, or the host of its address. The rest of the address can hold a private token.
fn name(row: &sqlx::postgres::PgRow) -> Result<String, FeedError> {
    let title: Option<String> = row.try_get("title")?;
    let title: String = title
        .unwrap_or_default()
        .chars()
        .filter(|letter| !is_invisible(*letter))
        .collect();
    if let Some(title) = one_line(Some(&title), NAME_CHARS) {
        return Ok(title);
    }
    let address: String = row.try_get("address")?;
    let host = url::Url::parse(&address).ok().and_then(|url| {
        url.host_str()
            .map(|host| host.chars().take(NAME_CHARS).collect())
    });
    Ok(host.unwrap_or_else(|| "a feed".to_owned()))
}

/// Characters that show nothing themselves and can change how the text beside them is shown.
const fn is_invisible(letter: char) -> bool {
    matches!(letter, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// The title and the text. The contract bounds the text in bytes, and a letter can have four of them, so
/// the names get shorter until the text fits. The link stays whole.
fn text(
    arrived: &[(String, i64)],
    stopped: &[(String, &str)],
    web_origin: Option<&str>,
) -> (&'static str, Option<SafeMessage>) {
    let title = match (arrived.is_empty(), stopped.len()) {
        (false, _) => "New entries in your feeds",
        (true, 1) => "A feed needs your attention",
        (true, _) => "Some feeds need your attention",
    };
    let message = (1..=NAME_CHARS)
        .rev()
        .find_map(|name| SafeMessage::parse(&sentences(arrived, stopped, web_origin, name)).ok());
    (title, message)
}

/// The text with at most `name_chars` characters of each name.
fn sentences(
    arrived: &[(String, i64)],
    stopped: &[(String, &str)],
    web_origin: Option<&str>,
    name_chars: usize,
) -> String {
    let mut parts = Vec::new();
    if !arrived.is_empty() {
        let entries: i64 = arrived.iter().map(|(_, entries)| entries).sum();
        parts.push(format!(
            "{entries} new {} came from {}: {}.",
            if entries == 1 { "entry" } else { "entries" },
            feeds(arrived.len()),
            listed(arrived, NAMED_FEEDS, name_chars),
        ));
    }
    if !stopped.is_empty() {
        parts.push(format!(
            "Ratatoskr no longer reads {}: {}.",
            feeds(stopped.len()),
            listed(stopped, NAMED_STOPS, name_chars),
        ));
    }
    let call = if arrived.is_empty() {
        "See your feeds"
    } else {
        "Read them"
    };
    parts.push(web_origin.map_or_else(
        || format!("{call} in Ratatoskr under Feeds."),
        |web| format!("{call} in Ratatoskr: {web}/feeds"),
    ));
    parts.join(" ")
}

fn feeds(count: usize) -> String {
    format!("{count} feed{}", if count == 1 { "" } else { "s" })
}

/// `One (3), Two (1) and 4 more`.
fn listed<T: core::fmt::Display>(
    items: &[(String, T)],
    longest: usize,
    name_chars: usize,
) -> String {
    let named: Vec<String> = items
        .iter()
        .take(longest)
        .map(|(name, fact)| {
            let name: String = name.chars().take(name_chars).collect();
            format!("{} ({fact})", name.trim_end())
        })
        .collect();
    let more = items.len().saturating_sub(longest);
    let more = if more == 0 {
        String::new()
    } else {
        format!(" and {more} more")
    };
    format!("{}{more}", named.join(", "))
}
