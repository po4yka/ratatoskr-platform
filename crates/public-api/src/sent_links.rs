//! Whether a link that a user sent leads to a post of X, Instagram or Threads.
//!
//! The answer chooses the service that captures the link, so each rule here is no wider than the
//! grammar of that service. A link that it does not take, such as a profile, stays with the
//! extractor. The rules read the text of the link only: a link that a parser would first have to
//! repair is not one that the service reads the same way.

use platform_core::config::SocialService;
use ratatoskr_social_contracts::PostPermalink;

/// The service of the post that `url` names, and the link as the command carries it.
///
/// The command takes `https` only, and all three providers serve their posts there. So an `http`
/// link gets that scheme, and nothing else in it changes.
pub(crate) fn post_of(url: &str) -> Option<(SocialService, PostPermalink)> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let address = rest.split(['?', '#']).next()?;
    // A host with credentials or a port equals none of the names below.
    let (host, path) = address.split_once('/')?;
    let segments: Vec<&str> = path.strip_suffix('/').unwrap_or(path).split('/').collect();
    let provider = match host.to_ascii_lowercase().as_str() {
        "x.com" | "www.x.com" | "mobile.x.com" | "twitter.com" | "www.twitter.com"
        | "mobile.twitter.com" => is_x_post(&segments).then_some(SocialService::X),
        "instagram.com" | "www.instagram.com" | "m.instagram.com" | "instagr.am"
        | "www.instagr.am" => is_instagram_post(&segments).then_some(SocialService::Instagram),
        "threads.net" | "www.threads.net" | "threads.com" | "www.threads.com" => {
            is_threads_post(&segments).then_some(SocialService::Threads)
        }
        _ => None,
    }?;
    let permalink = PostPermalink::parse(&format!("https://{rest}")).ok()?;
    Some((provider, permalink))
}

/// `.../status/<id>`, with anything after it, such as `/photo/1`.
fn is_x_post(segments: &[&str]) -> bool {
    let mut segments = segments.iter();
    segments.any(|segment| matches!(*segment, "status" | "statuses"))
        && segments.next().is_some_and(|id| {
            matches!(id.len(), 1..=19) && id.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// `/p/<code>`, `/reel/<code>`, `/reels/<code>` or `/tv/<code>`, also after the name of a user.
fn is_instagram_post(segments: &[&str]) -> bool {
    let ([form, code] | [_, form, code]) = segments else {
        return false;
    };
    matches!(*form, "p" | "reel" | "reels" | "tv") && is_code(code, 64)
}

/// `/@<handle>/post/<code>`, or `/t/<code>`, because the code alone names a post of Threads.
fn is_threads_post(segments: &[&str]) -> bool {
    let (user, code) = match segments {
        ["t", code] => return is_code(code, 128),
        [user, "post", code] => (user, code),
        _ => return false,
    };
    let is_handle = user.strip_prefix('@').is_some_and(|handle| {
        matches!(handle.len(), 1..=30)
            && handle
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_'))
    });
    is_handle && is_code(code, 128)
}

fn is_code(code: &str, longest: usize) -> bool {
    (1..=longest).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "assertions in a test")]
mod tests {
    use super::{SocialService, post_of};

    #[test]
    fn a_link_to_a_post_names_its_provider() {
        use SocialService::{Instagram, Threads, X};
        for (url, provider) in [
            ("https://x.com/user/status/1234567890123456789", X),
            ("https://twitter.com/user/statuses/20", X),
            ("https://mobile.twitter.com/user/status/20?s=20&t=abc", X),
            ("https://x.com/i/web/status/20", X),
            ("https://x.com/user/status/20/photo/1", X),
            ("https://X.com/user/status/20/", X),
            ("https://www.instagram.com/p/Cx1Abc_-Gh/", Instagram),
            ("https://instagram.com/reel/Cx1?igsh=abc", Instagram),
            ("https://www.instagram.com/reels/Cx1", Instagram),
            ("https://www.instagram.com/tv/Cx1/", Instagram),
            ("https://www.instagram.com/some.user/p/Cx1/", Instagram),
            ("https://m.instagram.com/p/Cx1#top", Instagram),
            ("https://instagr.am/p/Cx1", Instagram),
            ("https://www.threads.com/@some.user/post/Cx1", Threads),
            ("https://threads.net/@User_1/post/Cx1/?xmt=abc", Threads),
            ("https://www.threads.com/t/Cx1", Threads),
            ("https://threads.net/t/Cx1Abc_-Gh/?xmt=abc", Threads),
        ] {
            let (found, permalink) = post_of(url).expect(url);
            assert_eq!(found, provider, "{url}");
            assert_eq!(permalink.as_str(), url);
        }
    }

    #[test]
    fn an_http_link_is_sent_as_https() {
        let (_, permalink) = post_of("http://x.com/user/status/20?s=20").expect("a post");
        assert_eq!(permalink.as_str(), "https://x.com/user/status/20?s=20");
    }

    #[test]
    fn a_link_that_no_social_service_takes_stays_with_the_extractor() {
        let long_id = format!("https://x.com/user/status/{}", "1".repeat(20));
        let long_code = format!("https://instagram.com/p/{}", "a".repeat(65));
        let long_handle = format!("https://threads.com/@{}/post/Cx1", "a".repeat(31));
        let long_short_link = format!("https://threads.com/t/{}", "a".repeat(129));
        let long_link = format!("https://x.com/user/status/20?q={}", "a".repeat(2000));
        for url in [
            "https://example.test/user/status/20",
            "https://x.com",
            "https://x.com/user",
            "https://x.com/user/status",
            "https://x.com/user/status/",
            "https://x.com/user/status/abc",
            "https://x.com/user/article/20",
            "https://x.com/search?q=/status/20",
            "https://x.com.evil.example/user/status/20",
            "https://evil.example/x.com/user/status/20",
            "https://x.com@evil.example/user/status/20",
            "https://user@x.com/user/status/20",
            "https://x.com:8443/user/status/20",
            "https://pro.x.com/user/status/20",
            "https://t.co/abc",
            "https://www.instagram.com/some.user/",
            "https://www.instagram.com/stories/user/123/",
            "https://www.instagram.com/p/",
            "https://www.instagram.com/p/a%20b/",
            "https://www.threads.com/@some.user",
            "https://www.threads.com/t",
            "https://www.threads.com/t/",
            "https://www.threads.com/t/Cx1/media",
            "https://www.threads.com/T/Cx1",
            "https://www.threads.com/@some.user/t/Cx1",
            "https://www.threads.com/t/a%20b",
            "https://www.threads.com/some.user/post/Cx1",
            "https://www.threads.com/@some.user/post/Cx1/media",
            "ftp://x.com/user/status/20",
            "https://x.com/user/status/20?q=ü",
            "x.com/user/status/20",
            long_id.as_str(),
            long_code.as_str(),
            long_handle.as_str(),
            long_short_link.as_str(),
            long_link.as_str(),
        ] {
            assert!(post_of(url).is_none(), "{url}");
        }
    }
}
