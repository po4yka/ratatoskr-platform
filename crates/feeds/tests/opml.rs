//! The import of the subscriptions of another reader.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

mod support;

use platform_feeds::{FeedState, Imported, MAX_FEEDS, addresses, import};
use platform_persistence::test_support::TestDatabase;

use support::{now, subscribe, user};

const DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- An export. -->
<opml version="2.0">
  <head><title>Subscriptions &amp; more</title></head>
  <body>
    <outline text="Tech">
      <outline type="rss" text="One" xmlUrl="https://one.test/feed?a=1&amp;b=2" htmlUrl="https://one.test/"/>
      <outline text="Deeper"><outline text="Two" xmlurl="two.test/rss"></outline></outline>
    </outline>
    <outline text="Again" xmlUrl="https://two.test/rss#top"/>
    <outline text="Mail" xmlUrl="mailto:someone@example.test"/>
    <outline text="Empty" xmlUrl=" "/>
    <other xmlUrl="https://other.test/feed"/>
  </body>
</opml>
"#;

#[test]
fn a_document_gives_its_addresses_in_order() {
    let expected = [
        "https://one.test/feed?a=1&b=2",
        "two.test/rss",
        "https://two.test/rss#top",
        "mailto:someone@example.test",
    ];
    assert_eq!(addresses(DOCUMENT.as_bytes()).unwrap(), expected);
    let marked = format!("\u{feff}{DOCUMENT}");
    assert_eq!(addresses(marked.as_bytes()).unwrap(), expected);
    assert!(addresses(b"<opml><body/></opml>").unwrap().is_empty());
}

#[test]
fn a_document_that_is_no_complete_opml_is_refused() {
    let cut = DOCUMENT.split("</body>").next().unwrap();
    for wrong in [
        "",
        "https://one.test/feed",
        "{}",
        "<opml/>",
        "<rss><outline xmlUrl=\"https://one.test/feed\"/></rss>",
        "<opml></opml><opml></opml>",
        "<opml><outline xmlUrl=\"https://one.test/feed\"></opml>",
        "<opml><outline xmlUrl=https://one.test/feed /></opml>",
        cut,
        // Nothing that a document declares is expanded.
        "<!DOCTYPE opml [<!ENTITY a \"https://one.test/\">]><opml><outline xmlUrl=\"&a;\"/></opml>",
    ] {
        assert!(addresses(wrong.as_bytes()).is_err(), "{wrong}");
    }
    assert!(addresses(b"<opml a=\"\xff\"></opml>").is_err());
}

#[tokio::test]
async fn an_import_adds_what_is_new_and_a_repeat_adds_nothing() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let other = user(pool).await;
    subscribe(pool, owner, "https://two.test/rss", 0).await;
    subscribe(pool, other, "https://one.test/feed?a=1&b=2", 0).await;
    let found = addresses(DOCUMENT.as_bytes()).unwrap();

    let imported = import(pool, owner, &found, now()).await.unwrap();
    let expected = Imported {
        added: 1,
        existing: 2,
        refused: 1,
        over_limit: 0,
    };
    assert_eq!(imported, expected);
    let page = platform_feeds::list(pool, owner, 10, 0, now())
        .await
        .unwrap();
    let new = page
        .feeds
        .iter()
        .find(|feed| feed.address == "https://one.test/feed?a=1&b=2")
        .expect("the new feed");
    assert_eq!(new.state, FeedState::Pending);
    assert_eq!(page.feeds.len(), 2);

    let again = import(pool, owner, &found, now()).await.unwrap();
    assert_eq!((again.added, again.existing), (0, 3));

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_import_stops_at_the_limit_of_the_user() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    subscribe(pool, owner, "https://first.test/feed", 0).await;
    let many: Vec<String> = (0..MAX_FEEDS + 5)
        .map(|number| format!("https://host{number}.test/feed"))
        .collect();
    let imported = import(pool, owner, &many, now()).await.unwrap();
    assert_eq!((imported.added, imported.over_limit), (199, 6));

    harness.cleanup().await.expect("cleanup");
}
