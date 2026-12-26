//! The list of subscriptions of another feed reader, as an OPML document.

use quick_xml::Reader;
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use sqlx::PgPool;
use uuid::Uuid;

use crate::subscriptions::{insert, known_addresses};
use crate::{FeedError, MAX_FEEDS, lock_owner, normalize_address};

/// The document is no OPML that can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the document is no readable OPML")]
pub struct NoOpml;

/// What [`import`] did with each feed of the document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Imported {
    /// New subscriptions.
    pub added: usize,
    /// Feeds that the user has already, and repeated ones.
    pub existing: usize,
    /// Feeds whose address no subscription can have.
    pub refused: usize,
    /// Feeds without a place, because the user has [`MAX_FEEDS`] subscriptions.
    pub over_limit: usize,
}

/// The address of each feed in `document`, in its order and as it is written there.
///
/// A folder is an outline without an address, and its feeds count like all others. No entity of the
/// document is expanded, and nothing is loaded.
///
/// # Errors
///
/// [`NoOpml`] when the document is not UTF-8, is broken or cut, or has another root than `opml`.
pub fn addresses(document: &[u8]) -> Result<Vec<String>, NoOpml> {
    let document = core::str::from_utf8(document).map_err(|_| NoOpml)?;
    let mut reader = Reader::from_str(document.trim_start_matches('\u{feff}'));
    let mut addresses = Vec::new();
    let mut depth = 0_usize;
    let mut started = false;
    loop {
        match reader.read_event().map_err(|_| NoOpml)? {
            Event::Start(element) => {
                if depth == 0 && (started || element.local_name().as_ref() != "opml") {
                    return Err(NoOpml);
                }
                started = true;
                depth += 1;
                addresses.extend(address(&element)?);
            }
            Event::Empty(element) if depth > 0 => addresses.extend(address(&element)?),
            Event::Empty(_) => return Err(NoOpml),
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Eof if started && depth == 0 => return Ok(addresses),
            Event::Eof => return Err(NoOpml),
            _ => {}
        }
    }
}

/// `xmlUrl` of an outline. Some readers write it in lower case.
fn address(element: &BytesStart<'_>) -> Result<Option<String>, NoOpml> {
    if element.local_name().as_ref() != "outline" {
        return Ok(None);
    }
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|_| NoOpml)?;
        if attribute.key.as_ref().eq_ignore_ascii_case("xmlUrl") {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|_| NoOpml)?;
            return Ok((!value.trim().is_empty()).then(|| value.into_owned()));
        }
    }
    Ok(None)
}

/// Subscribe `owner` to each of `addresses` while there is room. Nothing of the entries that are there
/// already is captured. The same document again adds nothing.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer. Then no feed was added.
pub async fn import(
    pool: &PgPool,
    owner: Uuid,
    addresses: &[String],
    now: jiff::Timestamp,
) -> Result<Imported, FeedError> {
    let mut transaction = pool.begin().await?;
    lock_owner(&mut transaction, owner).await?;
    let (mut count, mut known) = known_addresses(&mut transaction, owner).await?;
    let mut imported = Imported::default();
    for address in addresses {
        let Some(address) = normalize_address(address) else {
            imported.refused += 1;
            continue;
        };
        if known.contains(&address) {
            imported.existing += 1;
        } else if count >= MAX_FEEDS {
            imported.over_limit += 1;
        } else {
            insert(&mut transaction, owner, &address, 0, now).await?;
            known.insert(address);
            count += 1;
            imported.added += 1;
        }
    }
    transaction.commit().await?;
    Ok(imported)
}
