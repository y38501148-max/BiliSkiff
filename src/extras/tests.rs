use super::*;
use serde_json::json;
use std::fs;

fn example() -> Details<'static> {
    Details {
        bvid: "BV1UT4y1Q7GV",
        cid: 541224218,
        title: "茶 & <海>",
        part: "P1",
        author: "作者",
        cover_url: "http://i0.hdslb.com/bfs/archive/abc938cf54ca0ffa3cef6a4acce0e9734903caa4.jpg",
        duration_ms: 61000,
        page: 1,
        ep_id: None,
    }
}

#[test]
fn resource_hosts_and_unmodified_cover() {
    let url = cdn_url("//i0.hdslb.com/bfs/archive/x.jpg@480w.webp?t=123", true).unwrap();
    assert_eq!(url.as_str(), "https://i0.hdslb.com/bfs/archive/x.jpg");
    assert!(
        cdn_url(
            "https://aisubtitle.hdslb.com/bfs/ai_subtitle/x?key=valid",
            false
        )
        .is_ok()
    );
    for bad in [
        "https://i0.hdslb.com.example.org/bfs/x",
        "https://i0.hdslb.com@evil.test/bfs/x",
        "https://x:p@i0.hdslb.com/bfs/x",
        "https://i0.hdslb.com:9000/bfs/x",
        "https://127.0.0.1/",
        "file:///tmp/foo",
        "https://i0.hdslb.com.evil/bfs/x",
    ] {
        assert!(cdn_url(bad, false).is_err());
        assert!(cdn_url(bad, true).is_err());
    }
}

#[test]
fn language_selection_and_invalid_labels() {
    let player = json!({"subtitle":{"subtitles":[
        {"lan":"../../en","subtitle_url":"bad"},
        {"lan":"en","lan_doc":"英语","subtitle_url":"en"},
        {"lan":"ai-zh","subtitle_url":"ai"},
        {"lan":"zh-Hans","subtitle_url":"zh"}
    ]}});
    assert_eq!(subtitle::select(&player, None).unwrap().1, "zh");
    for lang in ["zh", "ZH_hans"] {
        assert_eq!(subtitle::select(&player, Some(lang)).unwrap().1, "zh");
    }
    assert_eq!(subtitle::select(&player, Some("英语")).unwrap().1, "en");
    assert!(subtitle::select(&player, Some("es")).is_err());
    assert!(subtitle::select(&json!({}), None).is_err());
}

#[test]
fn subtitle_times_escaping_and_export() {
    let input = serde_json::to_vec(&json!({"url":"private","body":[
        {"from":59.9999,"to":3601.251,"content":"甲\n乙","subtitle_url":"private"}
    ]}))
    .unwrap();
    let render = |fmt| String::from_utf8(subtitle::render(&input, fmt).unwrap()).unwrap();
    assert_eq!(
        render("srt"),
        "1\n00:01:00,000 --> 01:00:01,251\n甲\n乙\n\n"
    );
    assert!(render("ass").contains("0:01:00.00,1:00:01.25,Default,,0,0,0,,甲\\N乙"));
    assert_eq!(render("txt"), "甲\n乙\n");
    assert!(!render("json").contains("private"));
    let cmd = br#"{"body":[{"from":0,"to":1,"content":"{\\p1}a"}]}"#;
    assert!(
        !String::from_utf8(subtitle::render(cmd, "ass").unwrap())
            .unwrap()
            .contains(r"{\p1}")
    );
    for bad in [
        r#"{"body":[]}"#,
        r#"{"body":[{"from":1,"to":0,"content":"no"}]}"#,
        "[]",
    ] {
        assert!(subtitle::render(bad.as_bytes(), "srt").is_err());
    }
}

#[test]
fn no_overwrite_cancellation_and_resource_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("片名 1.mp4");
    let cancel = AtomicBool::new(false);
    let first = publish(&path, "zh-cn.srt", b"first", &cancel).unwrap();
    assert!(publish(&path, "zh-cn.srt", b"again", &cancel).is_err());
    assert_eq!(fs::read(first).unwrap(), b"first");
    assert!(publish(&path, "../unsafe", b"", &cancel).is_err());
    assert_eq!(bounded(&b"abc"[..], 2, &cancel), Err(TOO_LARGE));
    cancel.store(true, Ordering::Relaxed);
    assert!(publish(&path, "nfo", b"x", &cancel).is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn repeated_parts_reuse_cover_and_keep_already_saved_files() {
    let dir = tempfile::tempdir().unwrap();
    let api = Api::new(true).unwrap();
    let cancel = AtomicBool::new(false);
    let mut d = example();
    d.cover_url = "synthetic-cover";
    let mut batch = Batch {
        cover: Some((d.cover_url.into(), ("png".into(), b"cached".to_vec()))),
    };
    let opts = Extras {
        cover: true,
        ..Default::default()
    };
    for part in ["one", "two"] {
        let media = dir.path().join(format!("{part}.mp4"));
        let result = batch.save(&api, None, &d, &opts, &media, &cancel);
        assert!(result.warnings.is_empty());
        assert_eq!(fs::read(media.with_extension("png")).unwrap(), b"cached");
        let again = Batch::default().save(&api, None, &d, &opts, &media, &cancel);
        assert!(again.paths.is_empty() && again.warnings.is_empty());
    }
}

#[test]
fn nfo_is_independent_of_network_errors() {
    let api = Api::new(true).unwrap();
    let mut d = example();
    d.cover_url = "https://evil.test/?token=secret";
    let opts: Extras = serde_json::from_value(json!({"cover":true,"nfo":true})).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("test.m4a");
    fs::write(&media, b"audio").unwrap();
    let report = Batch::default().save(&api, None, &d, &opts, &media, &AtomicBool::new(false));
    assert_eq!(report.paths, vec![media.with_extension("nfo")]);
    assert_eq!(report.warnings.len(), 1);
    assert!(!report.warnings[0].contains("secret"));
    assert_eq!(fs::read(&media).unwrap(), b"audio");
    let xml = fs::read_to_string(&report.paths[0]).unwrap();
    assert!(xml.contains("茶 &amp; &lt;海&gt; - P1"));
    assert!(xml.contains("<runtime>2</runtime>"));
    let repeat = Batch::default().save(
        &api,
        None,
        &d,
        &Extras {
            nfo: true,
            ..Default::default()
        },
        &media,
        &AtomicBool::new(false),
    );
    assert!(repeat.paths.is_empty() && repeat.warnings.is_empty());
    assert!(!xml.contains("secret"));
}

#[test]
#[ignore = "requires access to a public Bilibili CC sample"]
fn public_cover_and_comments() {
    let opts = Extras {
        cover: true,
        danmaku: true,
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("公开测试.mp4");
    let result = Batch::default().save(
        &Api::new(false).unwrap(),
        None,
        &example(),
        &opts,
        &media,
        &AtomicBool::new(false),
    );
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(result.paths.len(), 2);
    assert!(
        fs::read(media.with_extension("jpg"))
            .unwrap()
            .starts_with(&[255, 216, 255])
    );
    assert!(
        fs::read_to_string(media.with_extension("xml"))
            .unwrap()
            .contains("<chatid>541224218</chatid>")
    );
}
