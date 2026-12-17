use super::*;
use easl_desktop::BoardSnapshot;
use serde_json::{Value, json};

fn tile(id: &str, path: &str, rev: u64) -> Value {
    json!({"type": "image", "id": id, "props": {"path": path}, "rev": rev,
        "z": 0, "frame": {"x": 0, "y": 0, "w": 300, "h": 200}})
}

fn scene(objects: Vec<Value>) -> Scene {
    let snapshot: BoardSnapshot = serde_json::from_str(
        &json!({
            "board": "board", "root": "/board", "revision": 1, "objects": objects
        })
        .to_string(),
    )
    .unwrap();
    Scene::from_snapshot(snapshot)
}

fn pixels(side: u32) -> Arc<RenderImage> {
    Arc::new(RenderImage::new([image::Frame::new(
        image::RgbaImage::new(side, side),
    )]))
}

fn discard(_: Option<usize>, image: Option<(u32, Arc<RenderImage>)>, bytes: &mut usize) {
    release(image, bytes, drop);
}

#[test]
fn visible_tiles_upgrade_without_a_blank_and_never_downgrade() {
    let body = Frame {
        x: 0.,
        y: 0.,
        w: 128.,
        h: 80.,
    };
    assert_eq!(tier(body, 1.), 128);
    assert_eq!(tier(body, 1.01), 256);
    assert_eq!(tier(Frame { h: 513., ..body }, 1.), 1024);
    assert_eq!(tier(Frame { h: 8_000., ..body }, 2.), 2048);
    let board = scene(vec![tile("image", "a.png", 1)]);
    let object = board.object("image").unwrap();
    let mut cache = Cache::default();
    assert!(cache.admit(object, 0, 128 * 128 * 4, drop));
    let low = pixels(64);
    cache.finish(&object.id, 128, Ok(Some(low.clone())), drop);
    assert!(cache.observe(object, 256).1);
    assert!(cache.admit(object, 0, 256 * 256 * 4, drop));
    assert!(
        matches!(cache.observe(object, 256), (Art::Preview(image), false) if Arc::ptr_eq(&image, &low))
    );
    let high = pixels(128);
    cache.finish(&object.id, 256, Ok(Some(high.clone())), drop);
    assert!(
        matches!(cache.observe(object, 128), (Art::Preview(image), false) if Arc::ptr_eq(&image, &high))
    );
    assert_eq!(cache.bytes, 128 * 128 * 4);
}

#[test]
fn original_only_blocks_its_tier_and_never_hides_a_preview() {
    let board = scene(vec![tile("image", "a.png", 1)]);
    let object = board.object("image").unwrap();
    let mut cache = Cache::default();
    cache.sync(Some((1, 1)), 1, Some(&board), discard);
    assert!(cache.admit(object, 0, 512 * 512 * 4, drop));
    cache.finish("image", 512, Ok(None), drop);
    assert!(matches!(
        cache.observe(object, 512),
        (Art::Fallback("No image preview"), false)
    ));
    assert!(matches!(
        cache.observe(object, 256),
        (Art::Fallback("No image preview"), true)
    ));
    assert!(cache.admit(object, 0, 256 * 256 * 4, drop));
    assert!(matches!(
        cache.observe(object, 256),
        (Art::Fallback("No image preview"), false)
    ));
    let low = pixels(256);
    cache.finish("image", 256, Ok(Some(low.clone())), drop);
    assert!(
        matches!(cache.observe(object, 1024), (Art::Preview(image), true) if Arc::ptr_eq(&image, &low))
    );
    assert!(cache.admit(object, 0, 1024 * 1024 * 4, drop));
    cache.finish("image", 1024, Ok(None), drop);
    for tier in [1024, 512, 256, 128, 512] {
        assert!(
            matches!(cache.observe(object, tier), (Art::Preview(image), false) if Arc::ptr_eq(&image, &low))
        );
    }
    cache.sync(Some((1, 2)), 2, Some(&board), discard);
    assert!(matches!(cache.observe(object, 512), (Art::Static, true)));
}

#[test]
fn a_failed_large_tier_does_not_block_a_smaller_preview() {
    let board = scene(vec![tile("image", "a.png", 1)]);
    let object = board.object("image").unwrap();
    let mut cache = Cache::default();
    assert!(cache.admit(object, 0, 2048 * 2048 * 4, drop));
    cache.finish(
        "image",
        2048,
        Err(TransportError::ReplyTooLarge.into()),
        drop,
    );
    assert!(matches!(
        cache.observe(object, 2048),
        (Art::Fallback("Image preview unavailable"), false)
    ));
    assert!(matches!(cache.observe(object, 1024), (Art::Static, true)));
    assert!(cache.admit(object, 0, 1024 * 1024 * 4, drop));
    let smaller = pixels(1024);
    cache.finish("image", 1024, Ok(Some(smaller.clone())), drop);
    assert!(
        matches!(cache.observe(object, 2048), (Art::Preview(image), false) if Arc::ptr_eq(&image, &smaller))
    );
}

#[test]
fn byte_and_entry_caps_evict_oldest_offscreen_and_pin_visible() {
    let board = scene(
        (0..=CACHE_ENTRIES)
            .map(|id| tile(&id.to_string(), "a.png", 1))
            .collect(),
    );
    let object = |id: usize| board.object(&id.to_string()).unwrap();
    let mut cache = Cache::default();
    let image = pixels(2048);
    let bytes = image.as_bytes(0).unwrap().len();
    for id in 0..4 {
        cache.frame += 1;
        let object = object(id);
        assert!(cache.admit(object, 0, bytes, drop));
        cache.finish(&object.id, 2048, Ok(Some(image.clone())), drop);
    }
    assert_eq!(cache.bytes, CACHE_BYTES);
    cache.frame += 1;
    for id in [0, 2, 3] {
        assert!(!cache.observe(object(id), 2048).1);
    }
    assert!(cache.admit(object(4), 0, bytes, drop));
    assert!(!cache.entries.contains_key("1"));
    cache.finish("4", 2048, Ok(Some(image)), drop);
    assert!(!cache.admit(object(5), 0, bytes, drop));
    assert_eq!(cache.bytes, CACHE_BYTES);

    let mut cache = Cache::default();
    for id in 0..CACHE_ENTRIES {
        cache.frame += 1;
        assert!(cache.admit(object(id), 0, 128 * 128 * 4, drop));
        cache.finish(&object(id).id, 128, Ok(None), drop);
    }
    assert!(cache.admit(object(CACHE_ENTRIES), 0, 128 * 128 * 4, drop));
    assert_eq!(cache.entries.len(), CACHE_ENTRIES);
    assert!(!cache.entries.contains_key("0"));
}

#[test]
fn a_reservation_that_cannot_fit_keeps_the_offscreen_raster() {
    let board = scene((0..5).map(|id| tile(&id.to_string(), "a.png", 1)).collect());
    let object = |id: usize| board.object(&id.to_string()).unwrap();
    let mut cache = Cache::default();
    let large = pixels(2048);
    let small = pixels(1024);
    let reserved = large.as_bytes(0).unwrap().len();
    for (id, tier, image) in [
        (0, 2048, &large),
        (1, 2048, &large),
        (2, 1024, &small),
        (3, 1024, &small),
    ] {
        let tile = object(id);
        assert!(cache.admit(tile, 0, image.as_bytes(0).unwrap().len(), drop));
        cache.finish(&tile.id, tier, Ok(Some(Arc::clone(image))), drop);
    }
    assert!(cache.admit(object(2), 0, reserved, drop));
    cache.frame += 1;
    for id in [0, 1] {
        cache.observe(object(id), 2048);
    }
    assert!(!cache.admit(object(4), 1, 2 * reserved, drop));
    for (id, tier) in [(2, 2048), (3, 1024)] {
        assert!(
            matches!(cache.observe(object(id), tier), (Art::Preview(image), false) if Arc::ptr_eq(&image, &small))
        );
    }
}

#[test]
fn negative_cache_is_quiet_until_path_revision_deletion_or_opening_changes() {
    let scope = Some((1, 1));
    let first = scene(vec![tile("image", "a.png", 1)]);
    let object = first.object("image").unwrap();
    let mut cache = Cache::default();
    cache.sync(scope, 1, Some(&first), discard);
    assert!(cache.admit(object, 0, 128 * 128 * 4, drop));
    cache.finish(
        "image",
        128,
        Err(PreviewError::Transport(TransportError::Server {
            code: "not_found".into(),
            message: "missing".into(),
        })),
        drop,
    );
    for frame in 2..30 {
        cache.frame = frame;
        cache.sync(scope, frame, Some(&first), discard);
        assert!(matches!(
            cache.observe(object, 2048),
            (Art::Fallback("Image file not found"), false)
        ));
    }
    let path = scene(vec![tile("image", "b.png", 1)]);
    let object = path.object("image").unwrap();
    cache.sync(scope, 30, Some(&path), discard);
    assert!(cache.observe(object, 128).1);
    assert!(cache.admit(object, 0, 128 * 128 * 4, drop));
    cache.finish("image", 128, Err(PreviewError::Invalid("PNG")), drop);
    assert!(!cache.observe(object, 128).1);

    let revision = scene(vec![tile("image", "b.png", 2)]);
    let object = revision.object("image").unwrap();
    cache.sync(scope, 31, Some(&revision), discard);
    assert!(cache.observe(object, 128).1);
    assert!(cache.admit(object, 1, 128 * 128 * 4, drop));
    let mut canceled = None;
    cache.sync(
        Some((1, 2)),
        32,
        Some(&revision),
        |pending, image, bytes| {
            canceled = pending;
            discard(pending, image, bytes);
        },
    );
    assert_eq!(canceled, Some(1));
    assert!(cache.observe(object, 128).1);
    assert!(cache.admit(object, 0, 128 * 128 * 4, drop));
    cache.finish("image", 128, Ok(Some(pixels(64))), drop);
    cache.sync(Some((1, 2)), 33, Some(&scene(vec![])), discard);
    assert!(cache.entries.is_empty());
    assert_eq!(cache.bytes, 0);
}

#[test]
fn a_finished_worker_can_install_its_image_but_an_ended_opening_cannot() {
    let board = scene(vec![tile("image", "a.png", 1)]);
    let object = board.object("image").unwrap();
    let mut images = Images::default();
    for (scope, next) in [((1, 1), None), ((1, 2), Some((2, 1)))] {
        images.sync(Some(scope), 1, Some(&board), drop);
        assert!(images.cache.admit(object, 0, 128 * 128 * 4, drop));
        let (worker, cancel) = channel::bounded(1);
        images.jobs[0] = Some(Job {
            cancel: Some(cancel),
            outcome: channel::bounded(1).1,
            reserved: 128 * 128 * 4,
        });
        if let Some(next) = next {
            images.sync(Some(next), 2, Some(&board), drop);
            assert!(worker.is_closed());
        }
        drop(worker);
        let result = pixels(64);
        images.complete(0, &object.id, 128, Ok(Ok(Some(result.clone()))), drop);
        let (art, wanted) = images.observe(object, 128);
        if next.is_some() {
            assert!(matches!(art, Art::Static) && wanted);
        } else {
            assert!(matches!(art, Art::Preview(image) if Arc::ptr_eq(&image, &result)) && !wanted);
        }
    }
}

#[test]
fn a_closed_outcome_releases_its_slot_but_only_marks_a_current_job_unavailable() {
    let board = scene(vec![tile("image", "a.png", 1), tile("other", "b.png", 1)]);
    let object = board.object("image").unwrap();
    let reserved = 128 * 128 * 4;
    for invalidate in [false, true] {
        let mut images = Images::default();
        images.sync(Some((1, 1)), 1, Some(&board), drop);
        let objects = [object, board.object("other").unwrap()];
        for (slot, tile) in objects.into_iter().enumerate() {
            assert!(images.cache.admit(tile, slot, (slot + 1) * reserved, drop));
            let (_, cancel) = channel::bounded(1);
            let (send, outcome) = channel::bounded(1);
            drop(send);
            images.jobs[slot] = Some(Job {
                cancel: Some(cancel),
                outcome,
                reserved,
            });
        }
        if invalidate {
            images.sync(Some((1, 2)), 2, Some(&board), drop);
        }
        assert!(!images.begin());
        let outcome = images.jobs[0].as_ref().unwrap().outcome.clone();
        images.complete(0, &object.id, 128, smol::block_on(outcome.recv()), drop);
        assert!(images.begin());
        let (art, wanted) = images.observe(object, 128);
        if invalidate {
            assert!(matches!(art, Art::Static) && wanted);
        } else {
            assert!(matches!(art, Art::Fallback("Image preview unavailable")) && !wanted);
        }
    }
}

#[test]
fn disconnected_tiles_keep_their_last_snapshot_but_reject_an_inflight_render() {
    let mut video = tile("video", "a.mov", 1);
    video["type"] = json!("video");
    let board = scene(vec![video]);
    let object = board.object("video").unwrap();
    let mut images = Images::default();
    images.sync(Some((1, 1)), 1, Some(&board), drop);
    assert!(images.observe(object, 128).1);
    assert!(images.cache.admit(object, 0, 128 * 128 * 4, drop));
    let retained = pixels(64);
    images.cache.finish(&object.id, 128, Ok(Some(retained.clone())), drop);
    assert!(images.cache.admit(object, 0, 256 * 256 * 4, drop));
    let (worker, cancel) = channel::bounded(1);
    images.jobs[0] = Some(Job {
        cancel: Some(cancel),
        outcome: channel::bounded(1).1,
        reserved: 256 * 256 * 4,
    });
    images.pause();
    assert!(worker.is_closed());
    images.complete(0, &object.id, 256, Ok(Ok(Some(pixels(256)))), drop);
    assert!(matches!(images.observe(object, 256), (Art::Preview(image), true) if Arc::ptr_eq(&image, &retained)));
}
