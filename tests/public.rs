//! Opt-in network checks. Use the same public, freely licensed Blender short for all modes.
use anyhow::Result;
use biliskiff::{
    api::Api,
    auth::Challenge,
    download::{self, Outcome, Request},
    transfer::Mode,
};
use std::sync::atomic::AtomicBool;

const SAMPLE: &str = "https://www.bilibili.com/video/BV1UT4y1Q7GV?p=2";

#[test]
#[ignore = "requires Bilibili network access"]
fn public_metadata() -> Result<()> {
    let v = download::inspect(SAMPLE, None, false, None)?;
    assert_eq!(v.catalog.selected, 2);
    assert_eq!(v.catalog.entries[1].cid, 541222423);
    assert!(!v.formats.is_empty(), "{:?}", v.notice);
    assert!(!v.needs_login);
    let collection = download::inspect("BV18f4y1k7D4", Some(2), false, None)?;
    assert!(collection.catalog.collection);
    assert_eq!(collection.catalog.selected, 2);
    assert_ne!(
        collection.catalog.entries[0].bvid,
        collection.catalog.entries[1].bvid
    );
    let s = download::inspect(
        "https://www.bilibili.com/bangumi/play/ep262001",
        None,
        false,
        None,
    )?;
    assert_eq!(
        s.catalog.entries[s.catalog.selected - 1].ep_id,
        Some(262001)
    );
    assert!(s.needs_login || s.notice.is_some() || !s.formats.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires Bilibili network access, does not authenticate"]
fn login_challenge() -> Result<()> {
    let api = Api::new(false)?;
    let c = Challenge::start(&api)?;
    assert!(c.modules.len() >= 21);
    assert!(matches!(c.poll(&api)?, biliskiff::auth::Poll::Waiting));
    Ok(())
}

#[test]
#[ignore = "downloads the Creative Commons short to a temporary directory"]
fn public_media() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut request = Request {
        url: SAMPLE.into(),
        quality: "lowest".into(),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    for mode in [Mode::Video, Mode::Audio, Mode::Silent, Mode::Video] {
        request.mode = mode;
        let mut outcome = Outcome::default();
        download::run(&request, tmp.path(), None, &cancel, &mut outcome, |_| {})?;
        let paths = outcome
            .saved
            .iter()
            .chain(&outcome.skipped)
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), 1);
        assert!(paths[0].metadata()?.len() > 1024);
    }
    assert_eq!(tmp.path().read_dir()?.count(), 3);
    Ok(())
}
