use drive_core::update::{parse, verify};

const FEED: &str = r#"<?xml version="1.0"?><rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0"><channel>
<item><sparkle:version>3</sparkle:version><sparkle:shortVersionString>0.9.0</sparkle:shortVersionString><description><![CDATA[Old]]></description>
<enclosure url="https://example.org/a.tar.gz" sparkle:edSignature="AA=="/></item>
<item><sparkle:version>4</sparkle:version><sparkle:shortVersionString>0.10.0</sparkle:shortVersionString><description><![CDATA[- New]]></description>
<enclosure url="https://example.org/b.tar.gz" sparkle:edSignature="AA=="/></item>
<item><sparkle:shortVersionString>9.0</sparkle:shortVersionString><enclosure url="https://example.org/unsigned.tar.gz"/></item>
</channel></rss>"#;

#[test]
fn newest_signed_version() {
    let update = parse(FEED, "0.9.1").unwrap().unwrap();
    assert_eq!((update.version.as_str(), update.notes.as_str()), ("0.10.0", "- New"));
    assert!(parse(FEED, "0.10.0").unwrap().is_none());
    assert!(parse(FEED, "0.10.1").unwrap().is_none());
    assert!(parse("<html>", "0.1").is_err());
}

#[test]
fn signatures() {
    // Test 2 of RFC 8032.
    let (key, signature) = ("PUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=", "kqAJqfDUyrhyDoILX2QlQKKye1QWUD+Ps3YiI+vbadoIWsHkPhWZbkWPNhPQ8R2MOHsurrQwKu6wDSkWErsMAA==");
    verify(b"\x72", signature, key).unwrap();
    assert!(verify(b"\x73", signature, key).is_err());
    assert!(verify(b"\x72", "nonsense", key).is_err() && verify(b"\x72", signature, "nonsense").is_err());
}
