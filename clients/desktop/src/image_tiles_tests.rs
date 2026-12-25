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

fn preview(image: Arc<RenderImage>) -> ImagePreview {
    ImagePreview { image, span: f32::INFINITY, whole: false }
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
        matches!(cache.observe(object, 256), (Art::Preview(image, _), false) if Arc::ptr_eq(&image, &low))
    );
    let high = pixels(128);
    cache.finish(&object.id, 256, Ok(Some(high.clone())), drop);
    assert!(
        matches!(cache.observe(object, 128), (Art::Preview(image, _), false) if Arc::ptr_eq(&image, &high))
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
        matches!(cache.observe(object, 1024), (Art::Preview(image, _), true) if Arc::ptr_eq(&image, &low))
    );
    assert!(cache.admit(object, 0, 1024 * 1024 * 4, drop));
    cache.finish("image", 1024, Ok(None), drop);
    for tier in [1024, 512, 256, 128, 512] {
        assert!(
            matches!(cache.observe(object, tier), (Art::Preview(image, _), false) if Arc::ptr_eq(&image, &low))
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
        (Art::Failed("Image preview unavailable"), false)
    ));
    assert!(matches!(cache.observe(object, 1024), (Art::Static, true)));
    assert!(cache.admit(object, 0, 1024 * 1024 * 4, drop));
    let smaller = pixels(1024);
    cache.finish("image", 1024, Ok(Some(smaller.clone())), drop);
    assert!(
        matches!(cache.observe(object, 2048), (Art::Preview(image, _), false) if Arc::ptr_eq(&image, &smaller))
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
            matches!(cache.observe(object(id), tier), (Art::Preview(image, _), false) if Arc::ptr_eq(&image, &small))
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
            (Art::Failed("Image file not found"), false)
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
        images.sync(Some(scope), 1, Some(&board), |_, _| true, drop);
        assert!(images.cache.admit(object, 0, 128 * 128 * 4, drop));
        let (worker, cancel) = channel::bounded(1);
        images.jobs[0] = Some(Job {
            cancel: Some(cancel),
            outcome: channel::bounded(1).1,
            reserved: 128 * 128 * 4,
            render: None,
        });
        if let Some(next) = next {
            images.sync(Some(next), 2, Some(&board), |_, _| true, drop);
            assert!(worker.is_closed());
        }
        drop(worker);
        let result = pixels(64);
        images.complete(0, &object.id, 128, Ok(Ok(Some(preview(result.clone())))), drop);
        let (art, wanted) = images.observe(object, 128);
        if next.is_some() {
            assert!(matches!(art, Art::Static) && wanted);
        } else {
            assert!(matches!(art, Art::Preview(image, _) if Arc::ptr_eq(&image, &result)) && !wanted);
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
        images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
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
                render: None,
            });
        }
        if invalidate {
            images.sync(Some((1, 2)), 2, Some(&board), |_, _| true, drop);
        }
        assert!(!images.begin());
        let outcome = images.jobs[0].as_ref().unwrap().outcome.clone();
        images.complete(0, &object.id, 128, smol::block_on(outcome.recv()), drop);
        assert!(images.begin());
        let (art, wanted) = images.observe(object, 128);
        if invalidate {
            assert!(matches!(art, Art::Static) && wanted);
        } else {
            assert!(matches!(art, Art::Failed("Image preview unavailable")) && !wanted);
        }
    }
}

#[test]
fn a_failed_preview_names_what_the_host_found_wrong_for_that_size_only() {
    let board = scene(vec![tile("image", "a.png", 1)]);
    let object = board.object("image").unwrap();
    for (code, label) in [
        ("unreadable", "Image file unreadable"),
        ("too_large", "Image file too large"),
        ("refused", "Image path refused"),
        ("unavailable", "Image preview unavailable"),
    ] {
        let mut cache = Cache::default();
        assert!(cache.admit(object, 0, 256 * 256 * 4, drop));
        let error = TransportError::Server { code: code.into(), message: "fixture".into() };
        cache.finish("image", 256, Err(error.into()), drop);
        assert!(matches!(cache.observe(object, 256), (Art::Failed(shown), false) if shown == label), "{code}");
        // Another size can still load, and shows the static body while it is read.
        assert!(matches!(cache.observe(object, 512), (Art::Static, true)), "{code}");
    }
}

fn render_tile(id: &str, kind: &str) -> Value {
    let mut object = tile(id, "fixture", 1);
    object["type"] = json!(kind);
    if kind == "html" {
        object["props"] = json!({"html": "<p>fixture</p>"});
    }
    object
}

#[test]
fn snapshots_skip_tiles_without_what_the_app_renders() {
    let mut no_page = render_tile("no_page", "html");
    no_page["props"] = json!({"title": "No page"});
    let mut no_path = render_tile("no_path", "video");
    no_path["props"] = json!({"src": "clip.mp4"});
    let board = scene(vec![no_page, no_path, render_tile("page", "html")]);
    let [no_page, no_path, page] = ["no_page", "no_path", "page"].map(|id| board.object(id).unwrap());
    let mut images = Images::default();
    images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
    assert!(images.next_snapshot([(no_page, SNAPSHOT_SIDE), (no_path, SNAPSHOT_SIDE)].into_iter()).is_none());
    let visible = [(no_page, SNAPSHOT_SIDE), (page, SNAPSHOT_SIDE), (no_path, SNAPSHOT_SIDE)];
    assert_eq!(images.next_snapshot(visible.into_iter()).unwrap().0.id, "page");
}

fn start_snapshot(images: &mut Images, object: &BoardObject) -> channel::Sender<()> {
    let (reserved, _) = images.reserve(RENDER_SLOT, object, SNAPSHOT_SIDE, drop).unwrap();
    let (worker, cancel) = channel::bounded(1);
    images.jobs[RENDER_SLOT] = Some(Job {
        cancel: Some(cancel),
        outcome: channel::bounded(1).1,
        reserved,
        render: Some(RenderJob {
            id: object.id.clone(),
            tier: SNAPSHOT_SIDE,
            abort: channel::bounded(1).1,
        }),
    });
    worker
}

#[test]
fn snapshots_queue_only_visible_tiles_and_rotate_after_each_attempt() {
    let board = scene(vec![
        render_tile("html", "html"),
        render_tile("video", "video"),
        render_tile("outside", "html"),
    ]);
    let html = board.object("html").unwrap();
    let video = board.object("video").unwrap();
    let visible = [(html, SNAPSHOT_SIDE), (video, SNAPSHOT_SIDE)];
    let mut images = Images::default();
    assert!(images.next_snapshot(visible.into_iter()).is_none());
    images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
    assert!(images.next_snapshot(std::iter::empty()).is_none());
    assert!(images.render_ready.is_none());
    let (first, _) = images.next_snapshot(visible.into_iter()).unwrap();
    let _worker = start_snapshot(&mut images, first);
    assert!(images.next_snapshot(visible.into_iter()).is_none());
    assert!(images.begin(), "a render must not take an image preview slot");
    let completed_after = Instant::now();
    assert!(!images.complete(RENDER_SLOT, &first.id, SNAPSHOT_SIDE, Ok(Ok(None)), drop));
    assert!(images.render_ready.unwrap() >= completed_after + REFRESH);
    let (second, _) = images.next_snapshot(visible.into_iter()).unwrap();
    assert_ne!(first.id, second.id);
    assert!(images.next_snapshot(std::iter::empty()).is_none());
    assert_eq!(snapshot_tier(Frame { w: 4096., ..html.frame }, 2.), SNAPSHOT_SIDE);
}

#[test]
fn snapshots_cancel_stale_jobs_but_wait_for_the_worker_before_replacing_them() {
    let board = scene(vec![render_tile("video", "video")]);
    let video = board.object("video").unwrap();
    for reason in ["hidden", "tier", "revision", "geometry", "close", "disconnect", "switch"] {
        let mut images = Images::default();
        images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
        let retained = pixels(128);
        let _worker = start_snapshot(&mut images, video);
        assert!(images.complete(RENDER_SLOT, &video.id, SNAPSHOT_SIDE, Ok(Ok(Some(preview(retained.clone())))), drop));
        let worker = start_snapshot(&mut images, video);
        match reason {
            "hidden" | "tier" => images.cancel_hidden_render(|_, tier| reason == "tier" && tier == 128),
            "revision" | "geometry" => {
                let mut updated = render_tile("video", "video");
                if reason == "revision" {
                    updated["rev"] = json!(2);
                } else {
                    updated["frame"]["x"] = json!(30);
                }
                images.sync(Some((1, 1)), 2, Some(&scene(vec![updated])), |_, _| true, drop);
            }
            "close" | "disconnect" => images.pause(),
            "switch" => images.sync(Some((1, 2)), 2, Some(&board), |_, _| true, drop),
            _ => unreachable!(),
        }
        assert!(worker.is_closed(), "{reason}");
        assert!(images.next_snapshot([(video, SNAPSHOT_SIDE)].into_iter()).is_none());
        assert!(!images.complete(RENDER_SLOT, &video.id, SNAPSHOT_SIDE, Ok(Ok(Some(preview(pixels(256))))), drop));
        if matches!(reason, "revision" | "geometry" | "switch") {
            assert!(matches!(images.observe(video, SNAPSHOT_SIDE).0, Art::Static));
        } else {
            assert!(matches!(images.observe(video, SNAPSHOT_SIDE).0,
                Art::Preview(image, _) if Arc::ptr_eq(&image, &retained)), "{reason}");
        }
    }
}

#[test]
fn snapshot_failures_keep_last_good_pixels_or_static_fallback_without_redrawing() {
    let board = scene(vec![render_tile("html", "html")]);
    let html = board.object("html").unwrap();
    let mut images = Images::default();
    images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
    let _worker = start_snapshot(&mut images, html);
    assert!(
        images.complete(RENDER_SLOT, &html.id, SNAPSHOT_SIDE, Ok(Err(PreviewError::NoRenderer)), drop),
        "the next frame draws the page here"
    );
    assert!(matches!(images.observe(html, SNAPSHOT_SIDE).0, Art::Static));
    let visible = || [(html, SNAPSHOT_SIDE)].into_iter();
    assert!(images.next_snapshot(visible()).is_none());
    images.renderer_changed();
    assert!(images.next_snapshot(visible()).is_some());
    // The viewer's own drawing of it goes on until an app answers.
    assert!(images.undrawn(&html.id));
    let retained = pixels(SNAPSHOT_SIDE);
    let _worker = start_snapshot(&mut images, html);
    assert!(images.complete(RENDER_SLOT, &html.id, SNAPSHOT_SIDE, Ok(Ok(Some(preview(retained.clone())))), drop));
    assert!(!images.undrawn(&html.id));
    for result in [Ok(None), Err(PreviewError::Invalid("invalid PNG"))] {
        let _worker = start_snapshot(&mut images, html);
        assert!(!images.complete(RENDER_SLOT, &html.id, SNAPSHOT_SIDE, Ok(result), drop));
        assert!(matches!(images.observe(html, SNAPSHOT_SIDE).0,
            Art::Preview(image, _) if Arc::ptr_eq(&image, &retained)));
    }
    assert_eq!(images.cache.bytes, retained.as_bytes(0).unwrap().len());
    assert!(images.next_snapshot(visible()).is_some());
}

#[test]
fn an_app_that_comes_while_there_is_no_room_is_still_asked() {
    let board = scene(vec![render_tile("html", "html"), tile("photo", "a.png", 1)]);
    let [html, photo] = ["html", "photo"].map(|id| board.object(id).unwrap());
    let mut images = Images::default();
    images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
    let _worker = start_snapshot(&mut images, html);
    images.complete(RENDER_SLOT, &html.id, SNAPSHOT_SIDE, Ok(Err(PreviewError::NoRenderer)), drop);
    images.renderer_changed();
    // An image in view takes all of it.
    assert!(images.cache.admit(photo, 0, CACHE_BYTES, drop));
    images.cache.bytes = CACHE_BYTES;
    assert!(images.reserve(RENDER_SLOT, html, SNAPSHOT_SIDE, drop).is_none());
    images.cache.bytes = 0;
    let visible = || [(html, SNAPSHOT_SIDE)].into_iter();
    assert!(images.next_snapshot(visible()).is_some(), "the app is never asked");
    assert!(images.reserve(RENDER_SLOT, html, SNAPSHOT_SIDE, drop).is_some());
    assert!(images.next_snapshot(visible()).is_none(), "it is asked again and again");
}

#[test]
fn repeated_snapshots_share_the_raster_budget_and_evict_oldest_offscreen() {
    let board = scene((0..=64).map(|id| render_tile(&id.to_string(), "html")).collect());
    let object = |id: usize| board.object(&id.to_string()).unwrap();
    let mut cache = Cache::default();
    let image = pixels(SNAPSHOT_SIDE);
    let bytes = image.as_bytes(0).unwrap().len();
    let count = CACHE_BYTES / bytes;
    for i in 0..count {
        cache.frame += 1;
        assert!(cache.admit(object(i), RENDER_SLOT, bytes, drop));
        cache.finish(&object(i).id, SNAPSHOT_SIDE, Ok(Some(image.clone())), drop);
    }
    for i in 1..count {
        cache.observe(object(i), SNAPSHOT_SIDE);
    }
    assert!(cache.admit(object(count), RENDER_SLOT, bytes, drop));
    assert!(!cache.entries.contains_key("0"));
    cache.finish(&object(count).id, SNAPSHOT_SIDE, Ok(Some(image)), drop);
    assert_eq!(cache.bytes, CACHE_BYTES);
    assert!(!cache.admit(object(count), RENDER_SLOT, bytes, drop));
}

#[test]
fn a_whole_image_keeps_its_size_and_is_not_read_again_for_a_larger_tile() {
    let board = scene(vec![tile("image", "a.png", 1)]);
    let object = board.object("image").unwrap();
    let mut images = Images::default();
    images.sync(Some((1, 1)), 1, Some(&board), |_, _| true, drop);
    let (cancel, _stopped) = channel::bounded(1);
    let (_send, outcome) = channel::bounded(1);
    let _cancel = cancel;
    images.jobs[0] = Some(Job { cancel: Some(_stopped), outcome, reserved: 0, render: None });
    assert!(images.cache.admit(object, 0, 0, drop));
    let whole = ImagePreview { image: pixels(64), span: 1., whole: true };
    assert!(images.complete(0, "image", 128, Ok(Ok(Some(whole))), drop));
    assert!(matches!(images.observe(object, 2048), (Art::Preview(_, 1.), false)));
}

/// A board's images show at once when the user comes back to it, and are read again behind that.
#[test]
fn a_board_that_the_user_comes_back_to_shows_its_images_until_they_are_read_again() {
    let mut images = Images { link: Some(Link::Relay(easl_desktop::Relay::command("ssh host").unwrap())), ..Images::default() };
    let gone = std::cell::Cell::new(0);
    let board = |name: &str, rev: u64| {
        let snapshot = json!({"board": name, "root": "/", "revision": 1, "objects": [tile("image", "a.png", rev), tile("other", "b.png", 1)]});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    };
    let scope = std::cell::Cell::new(0);
    let visit = |images: &mut Images, scene: Option<&Scene>, open: &str| {
        scope.set(scope.get() + 1);
        images.sync(scene.map(|_| (1, scope.get())), scope.get(), scene, |_, board| open.contains(board), |_| gone.set(gone.get() + 1));
    };
    let read = |images: &mut Images, scene: &Scene, result| {
        let object = scene.object("image").unwrap();
        assert!(images.cache.admit(object, 0, 512 * 512 * 4, |_| gone.set(gone.get() + 1)));
        images.cache.finish("image", 512, result, |_| gone.set(gone.get() + 1));
    };
    // Whether the image shows, and whether it is to be read.
    let state = |images: &mut Images, scene: &Scene| {
        let (art, wanted) = images.observe(scene.object("image").unwrap(), 512);
        (matches!(art, Art::Preview(..)), wanted)
    };
    let (a, b) = (board("a", 1), board("b", 1));

    visit(&mut images, Some(&a), "a b");
    assert_eq!(state(&mut images, &a), (false, true));
    read(&mut images, &a, Ok(Some(pixels(512))));
    assert_eq!(state(&mut images, &a), (true, false));

    visit(&mut images, None, "a b");
    visit(&mut images, Some(&b), "a b");
    assert_eq!(state(&mut images, &b), (false, true), "the image of another board");
    visit(&mut images, Some(&a), "a b");
    assert_eq!((state(&mut images, &a), gone.get()), ((true, true), 0));
    read(&mut images, &a, Ok(Some(pixels(256))));
    assert_eq!((state(&mut images, &a), gone.get()), ((true, false), 1), "it is read over and over");
    assert_eq!(images.cache.bytes, 256 * 256 * 4);

    // The same board on another link, as after the host restarted; and its file is gone.
    visit(&mut images, Some(&a), "a b");
    assert_eq!(state(&mut images, &a), (true, true));
    read(&mut images, &a, Err(TransportError::Server { code: "not_found".into(), message: String::new() }.into()));
    assert!(matches!(images.observe(a.object("image").unwrap(), 512), (Art::Failed("Image file not found"), false)));

    // Neither a tile that changed nor a closed tab keeps its image.
    for (next, open) in [(board("a", 2), "a b"), (board("b", 1), "b")] {
        visit(&mut images, Some(&a), "a b");
        read(&mut images, &a, Ok(Some(pixels(64))));
        let before = gone.get();
        visit(&mut images, Some(&next), open);
        assert_eq!((gone.get(), images.cache.bytes), (before + 1, 0));
    }
}
