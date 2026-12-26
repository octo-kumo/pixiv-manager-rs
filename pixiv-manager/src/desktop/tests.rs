//! Render the same Root, editor and gallery used by the desktop. Input events
//! go through GPUI's dispatch and the platform text protocol.
use super::Desktop;
use gpui_kit::{
    self as gpui, base::Root, AppContext, Entity, EntityInputHandler, TestAppContext,
    VisualTestContext,
};

pub(super) fn window(cx: &mut TestAppContext) -> (Entity<Desktop>, &mut VisualTestContext) {
    cx.update(gpui::init);
    cx.update(super::editor::bind_keys);
    let mut view = None;
    let (_, cx) = cx.add_window_view(|w, cx| {
        let entity = cx.new(|cx| Desktop::new(w, cx));
        view = Some(entity.clone());
        Root::new(entity, w, cx)
    });
    (view.unwrap(), cx)
}

#[gpui_kit::test]
fn ime_composition(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    cx.update(|w, cx| {
        let input = view.read(cx).input.clone();
        input.update(cx, |state, cx| {
            state.focus(w, cx);
            state.replace_text_in_range(None, "🌃 ", w, cx);
            state.replace_and_mark_text_in_range(None, "ne", None, w, cx);
            state.replace_and_mark_text_in_range(None, "ねこ", None, w, cx);
            assert!(state.is_composing());
            state.replace_text_in_range(None, "猫", w, cx);
            assert!(!state.is_composing());
            assert_eq!(state.value(), "🌃 猫");
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(view.read(cx).input.read(cx).value(), "🌃 猫"));
}

#[gpui_kit::test]
fn query_paste_and_filters(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    cx.update(|w, cx| {
        let input = view.read(cx).input.clone();
        input.update(cx, |s, cx| {
            s.replace_text_in_range(None, "猫 #blue_hair -#hat views:>125", w, cx)
        });
    });
    cx.run_until_parked();
    cx.update(|w, cx| {
        assert_eq!(view.read(cx).input.read(cx).tokens().len(), 2);
        view.update(cx, |d, cx| d.edit("views:", "views:>200", w, cx));
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let state = view.read(cx).input.read(cx);
        assert_eq!(state.tokens().len(), 2);
        assert_eq!(state.value(), "猫 #blue_hair -#hat views:>200");
    });
}

fn seed(view: &Entity<Desktop>, cx: &mut VisualTestContext, n: u64) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("0.png");
    image::RgbaImage::new(16, 23).save(&path).unwrap();
    let mut data = pixiv_manager::library::Library::default();
    // Bookmarked in ID order, so the highest ID is the most recent.
    let works = (1..=n)
        .rev()
        .map(|id| {
            data.files.insert(
                id,
                [(0, path.clone()), (2, path.clone())].into_iter().collect(),
            );
            pixiv_manager::test_util::mock_illust(id)
        })
        .collect();
    data.catalog = pixiv_manager::search::Catalog::new(works, vec![], &data.index);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            d.offline();
            d.replace_library(std::sync::Arc::new(data));
            d.focus.focus(w, cx);
            d.refresh(cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(view.read(cx).hits.len(), n as usize));
    temp
}

#[gpui_kit::test]
fn keyboard_viewer_sparse_pages_and_bounds(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 3);
    cx.simulate_keystrokes("home enter");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((0, 0))));
    cx.simulate_keystrokes("pagedown pagedown");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((0, 2))));
    cx.simulate_keystrokes("pageup right right right");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((0, 2))));
    cx.simulate_keystrokes("left left");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((0, 0))));
    cx.simulate_keystrokes("right ctrl-cmd-right ctrl-cmd-right ctrl-cmd-right");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((2, 0))));
    cx.simulate_keystrokes("alt-left alt-left");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((0, 2))));
    cx.simulate_keystrokes("alt-right");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((1, 0))));
    cx.simulate_keystrokes("ctrl-cmd-left");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, Some((0, 0))));
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| assert_eq!(view.read(cx).viewer, None));
}

#[gpui_kit::test]
fn gallery_range_and_reset(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 12);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            d.gallery.cursor = Some(1);
            d.select_tile(
                6,
                gpui::Modifiers {
                    shift: true,
                    control: true,
                    platform: true,
                    ..Default::default()
                },
                w,
                cx,
            );
            assert_eq!(d.gallery.selection.len(), 6);
            assert!(d.viewer.is_none());
        })
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| assert!(view.read(cx).gallery.selection.is_empty()));
}

#[gpui_kit::test]
fn tag_completion_and_keyboard_dismissal(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 15);
    cx.update(|w, cx| {
        view.read(cx)
            .input
            .clone()
            .update(cx, |s, cx| s.focus(w, cx))
    });
    cx.simulate_input("#ca");
    cx.update(|_, cx| assert!(!view.read(cx).suggestions.is_empty()));
    cx.simulate_keystrokes("enter");
    cx.update(|_, cx| {
        let state = view.read(cx);
        assert_eq!(state.input.read(cx).tokens().len(), 1);
        assert!(state.suggestions.is_empty());
    });
}

#[gpui_kit::test]
fn settings_filters_resize_and_return(cx: &mut TestAppContext) {
    use gpui::test::TestWindowExt;
    let (view, cx) = window(cx);
    for width in [640., 1100., 1840.] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(790.)));
        for section in [
            "",
            "accounts",
            "viewer",
            "gallery",
            "downloads",
            "storage",
            "models",
            "network",
            "advanced",
        ] {
            cx.update(|w, cx| {
                view.update(cx, |d, cx| {
                    d.manager.open = true;
                    d.options
                        .find
                        .update(cx, |s, cx| s.set_value(section, w, cx));
                    cx.notify();
                });
                w.render_frame(cx);
            });
        }
    }
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| assert!(!view.read(cx).manager.open));
}

#[gpui_kit::test]
fn editor_multi_sort_and_exclusion(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 20);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            d.edit("order:views", "order:views", w, cx);
            d.edit("order:date", "order:date", w, cx);
            d.edit("is:ai", "-is:ai", w, cx);
            d.edit("order:views", "order:views_asc", w, cx);
            assert_eq!(
                d.input.read(cx).value(),
                "order:views_asc order:date -is:ai"
            );
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(!d.hits.is_empty(), "{}", d.notice);
    });
}

#[gpui_kit::test]
fn switching_to_cached_artist_preserves_pagination_and_closes_viewer(cx: &mut TestAppContext) {
    use pixiv_manager::app::services::online::Feed;
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 4);
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            d.browser.feed = Some(Feed::Artist(42));
            let mut user = pixiv_manager::test_util::mock_illust(42).user.unwrap();
            user.comment = Some("Artist biography".into());
            d.browser.profile = Some(super::artist::Artist::new(user, Default::default()));
            d.browser.next = Some("page-two".into());
            d.browser.auto = true;
            d.browser.local = Some(d.library.clone());
            let scroll = d.scroll.clone();
            d.offline();
            assert!(d.browser.profile.is_none() && d.browser.next.is_none());
            d.viewer = Some((0, 0));
            d.browse(Feed::Artist(42), false, cx);
            assert!(d.viewer.is_none());
            assert_eq!(
                d.browser.profile.as_ref().unwrap().user.comment.as_deref(),
                Some("Artist biography")
            );
            assert_eq!(d.browser.next.as_deref(), Some("page-two"));
            assert!(d.browser.auto && !d.browser.pending);
            assert!(std::rc::Rc::ptr_eq(&scroll.0, &d.scroll.0));
        })
    });
}

#[gpui_kit::test]
fn missing_full_page_does_not_substitute_another_page(cx: &mut TestAppContext) {
    use pixiv_manager::intelligence::PageKey;
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 1);
    cx.update(|_, cx| {
        let data = &view.read(cx).library;
        let key = PageKey { id: 1, page: 1 };
        assert!(data.image(key, true).is_none());
        assert!(data.image(key, false).is_some());
    });
}

#[gpui_kit::test]
fn natural_phrase_completes_in_place(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 6);
    cx.update(|w, cx| {
        view.read(cx)
            .input
            .clone()
            .update(cx, |s, cx| s.focus(w, cx))
    });
    cx.simulate_input("猫 views:>0 blue hair");
    cx.update(|_, cx| assert_eq!(view.read(cx).suggestions[0].0, "#blue_hair"));
    cx.simulate_keystrokes("tab");
    cx.update(|_, cx| {
        let d = view.read(cx);
        let input = d.input.read(cx);
        assert_eq!(input.value(), "猫 views:>0 #blue_hair");
        assert_eq!(input.tokens().len(), 1);
        assert!(d.suggestions.is_empty());
    });
}

#[gpui_kit::test]
fn bookmarks_default_to_recently_bookmarked_but_respect_sort(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 5);
    // Bookmark order disagrees with both IDs and creation dates.
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            let mut data = pixiv_manager::library::Library::default();
            data.files = d.library.files.clone();
            data.catalog = pixiv_manager::search::Catalog::new(
                [2, 5, 1, 4, 3]
                    .map(pixiv_manager::test_util::mock_illust)
                    .to_vec(),
                vec![],
                &data.index,
            );
            d.replace_library(std::sync::Arc::new(data));
            d.refresh(cx);
        })
    });
    cx.run_until_parked();
    let ids = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            view.read(cx)
                .hits
                .iter()
                .map(|h| h.key.id)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(ids(cx), [2, 5, 1, 4, 3]);
    cx.update(|w, cx| view.update(cx, |d, cx| d.edit("order:", "order:date", w, cx)));
    cx.run_until_parked();
    assert_eq!(ids(cx), [5, 4, 3, 2, 1]);
    cx.update(|w, cx| view.update(cx, |d, cx| d.edit("order:date", "order:added_asc", w, cx)));
    cx.run_until_parked();
    assert_eq!(ids(cx), [3, 4, 1, 5, 2]);
}

#[gpui_kit::test]
fn shift_click_queues_once_even_with_a_cursor(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 5);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            // Hold the worker busy to exercise dispatch without writing to a provider.
            d.browser.mutations.extend(90..102);
            d.gallery.cursor = Some(0);
            std::sync::Arc::make_mut(&mut d.browser.marks).insert(4, false);
            std::sync::Arc::make_mut(&mut d.browser.marks).insert(3, false);
            for i in [1, 1, 2, 3] {
                d.select_tile(
                    i,
                    gpui::Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
            }
            assert!(d.gallery.selection.is_empty());
            assert_eq!(d.browser.queued_count(), 2);
            assert!(d.browser.busy(3) && d.browser.busy(4));
        })
    });
}

#[gpui_kit::test]
fn wheel_glides_but_precise_scrolling_tracks_the_pointer(cx: &mut TestAppContext) {
    use gpui::{point, px, ScrollDelta, ScrollEvent};
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 80);
    let position = point(px(310.), px(155.));
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., -3.)),
        ..Default::default()
    });
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.glide.is_some());
        assert!(d.scroll.0.borrow().base_handle.offset().y > px(-96.));
    });
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(-30.))),
        ..Default::default()
    });
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.glide.is_none());
        assert!(d.scroll.0.borrow().base_handle.offset().y <= px(-30.));
    });
}

#[gpui_kit::test]
fn navigation_updates_before_the_provider_responds(cx: &mut TestAppContext) {
    use pixiv_manager::{app::services::online::Feed, search::Scope};
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 5);
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            let local = d.library.clone();
            d.browse(Feed::Recommended, false, cx);
            assert_eq!(d.browser.feed, Some(Feed::Recommended));
            assert!(d.browser.pending && d.hits.is_empty());
            d.offline();
            assert!(std::sync::Arc::ptr_eq(&local, &d.library));
            assert_eq!(d.spec.scope, Scope::Bookmarks);
            d.refresh(cx)
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.browser.feed.is_none() && !d.browser.pending);
        assert_eq!(d.hits.len(), 5);
        assert!(d.notice.is_empty());
    });
}

#[gpui_kit::test]
fn arrows_change_the_suggested_tag_and_escape_keeps_the_query(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 6);
    cx.update(|w, cx| {
        view.read(cx)
            .input
            .clone()
            .update(cx, |s, cx| s.focus(w, cx))
    });
    cx.simulate_input("tag");
    cx.simulate_keystrokes("down");
    cx.update(|_, cx| assert_eq!(view.read(cx).selected, 1));
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.suggestions.is_empty());
        assert_eq!(d.input.read(cx).value(), "tag");
    })
}

#[gpui_kit::test]
fn viewer_wheel_zooms_at_pointer_and_resets_on_page_change(cx: &mut TestAppContext) {
    use gpui::{point, px, ScrollDelta, ScrollEvent};
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 2);
    cx.simulate_keystrokes("home enter");
    cx.run_until_parked();
    let position = point(px(60.), px(60.));
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., 3.)),
        ..Default::default()
    });
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.zoom > 1.);
        assert!(d.pan.x >= px(0.) && d.pan.y > px(0.));
        assert_eq!(d.viewer, Some((0, 0)));
    });
    cx.simulate_keystrokes("pagedown");
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert_eq!(d.zoom, 1.);
        assert_eq!(d.pan, Default::default());
        assert_eq!(d.viewer, Some((0, 2)));
    });
}

#[gpui_kit::test]
fn visible_end_requests_one_page_without_clearing_results(cx: &mut TestAppContext) {
    use pixiv_manager::app::services::online::Feed;
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 40);
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            d.browser.feed = Some(Feed::Following);
            d.browser.next = Some("cursor".into());
            d.browser.auto = true;
            d.prepare_tiles(0..3, 4, cx);
            assert!(!d.browser.pending);
            d.prepare_tiles(5..8, 4, cx);
            assert!(d.browser.pending);
            d.prepare_tiles(5..8, 4, cx);
            assert_eq!(d.hits.len(), 40);
            assert_eq!(d.browser.next.as_deref(), Some("cursor"));
            d.offline();
        });
    });
}

#[gpui_kit::test]
fn inventory_swap_keeps_the_open_artwork_and_zoom(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 3);
    cx.simulate_keystrokes("home enter =");
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            let mut data = pixiv_manager::library::Library::default();
            data.files = d.library.files.clone();
            data.catalog = pixiv_manager::search::Catalog::new(
                (1..=4)
                    .rev()
                    .map(pixiv_manager::test_util::mock_illust)
                    .collect(),
                vec![],
                &data.index,
            );
            d.publish_local(std::sync::Arc::new(data), cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx);
        let (i, page) = d.viewer.unwrap();
        assert_eq!((i, page, d.hits[i].key.id), (1, 0, 3));
        assert!(d.zoom > 1.);
    });
}

#[gpui_kit::test]
fn escape_during_file_picker_keeps_accounts_open(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            d.manager.open = true;
            d.options.section = "Accounts";
            d.options.picking = Some("Bilibili");
            cx.notify();
        })
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| {
        view.update(cx, |d, _| {
            assert!(d.manager.open);
            assert_eq!(d.options.section, "Accounts");
            d.options.picking = None;
        });
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| assert!(!view.read(cx).manager.open));
}

#[gpui_kit::test]
fn typed_concurrency_is_bounded_and_settings_stay_visible(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    cx.run_until_parked();
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            d.manager.open = true;
            d.options.section = "Downloads";
            d.options.numbers[super::options::Numeric::Concurrent as usize].update(cx, |s, cx| {
                s.replace_text_in_range(Some(0..s.value().len()), "11", w, cx);
            });
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            assert_eq!(d.preferences.download_concurrency, 11);
            d.options.numbers[super::options::Numeric::Concurrent as usize].update(cx, |s, cx| {
                s.replace_text_in_range(Some(0..s.value().len()), "44", w, cx)
            });
            d.options.section = "Indexing";
            d.manager.running = Some(super::manage::Action::Palettes);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert_eq!(d.preferences.download_concurrency, 11);
        assert_eq!(d.options.section, "Indexing");
        assert!(d.manager.open);
    });
}

#[gpui_kit::test]
fn closing_a_clicked_tile_leaves_no_selection_border(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 3);
    cx.simulate_keystrokes("home");
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            assert!(d.gallery.keyboard_cursor);
            d.select_tile(1, Default::default(), w, cx)
        });
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(!d.gallery.keyboard_cursor);
        assert!(d.gallery.selection.is_empty());
        assert_eq!(d.gallery.cursor, Some(1));
    });
    cx.simulate_keystrokes("right");
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.gallery.keyboard_cursor);
        assert_eq!(d.gallery.cursor, Some(2));
    })
}

#[gpui_kit::test]
fn cached_twitter_pages_can_merge_rotate_reset_and_reopen(cx: &mut TestAppContext) {
    use super::transforms::Edit;
    use pixiv_manager::{
        image::cache::ImageCache, io::paths::AppPaths, media, viewer_tools::MergeAxis,
    };
    let (view, cx) = window(cx);
    let mut data = pixiv_manager::library::Library::default();
    let mut post = pixiv_manager::test_util::mock_illust(media::twitter_key(99111));
    post.page_count = Some(2);
    let cache = ImageCache::new(AppPaths::discover().image_cache_dir(), 1024);
    for page in 0..2 {
        let url = format!("https://media.example.invalid/split/{page}.png");
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_fn(45, 70, |x, y| {
            image::Rgba([(x + page * 45) as u8, y as u8, 0, 255])
        })
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
        cache.insert(&url, bytes.into_inner());
        post.meta_pages.push(
            serde_json::from_value(serde_json::json!({"image_urls":{"original":url}})).unwrap(),
        );
    }
    data.catalog = pixiv_manager::search::Catalog::new(vec![post], vec![], &data.index);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            d.offline();
            d.replace_library(std::sync::Arc::new(data));
            d.focus.focus(w, cx);
            d.refresh(cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("home enter");
    cx.run_until_parked();
    let first = cx.update(|_, cx| {
        let d = view.read(cx);
        assert_eq!(d.browser.originals.len(), 2);
        d.browser.image.clone().unwrap()
    });
    cx.update(|_, cx| assert!(first.is_asset_cached(cx)));
    cx.simulate_keystrokes("right");
    cx.update(|_, cx| {
        assert!(!first.is_asset_cached(cx));
        assert_eq!(view.read(cx).browser.originals.len(), 2);
    });
    cx.simulate_keystrokes("left");
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.browser.loading.is_none());
        assert!(std::sync::Arc::ptr_eq(
            &first,
            d.browser.image.as_ref().unwrap()
        ));
    });
    for (edit, expected) in [
        (Edit::Merge(MergeAxis::Horizontal), Some((90, 70))),
        (Edit::Turn(1), Some((70, 90))),
        (Edit::Merge(MergeAxis::Vertical), Some((140, 45))),
        (Edit::Reset, None),
    ] {
        cx.update(|_, cx| view.update(cx, |d, cx| d.apply_transform(Some(edit), cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let d = view.read(cx);
            assert_eq!(
                d.transform.rendered.as_ref().map(|im| {
                    let size = im.size(0);
                    (size.width.0, size.height.0)
                }),
                expected
            );
        });
    }
    // Simulate a cold second page with automatic preload turned off.
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            std::sync::Arc::make_mut(&mut d.preferences).auto_preload = 0;
            let (second, _) = d.browser.originals.pop_back().unwrap();
            assert_eq!(second.page, 1);
            d.apply_transform(Some(Edit::Merge(MergeAxis::Vertical)), cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let size = view.read(cx).transform.rendered.as_ref().unwrap().size(0);
        assert_eq!((size.width.0, size.height.0), (45, 140));
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.transform.rendered.is_none());
        assert!(d.browser.image.is_none());
        assert!(!first.is_asset_cached(cx));
    });
    cx.simulate_keystrokes("enter");
    cx.update(|_, cx| {
        assert!(std::sync::Arc::ptr_eq(
            &first,
            view.read(cx).browser.image.as_ref().unwrap()
        ))
    });
    cx.run_until_parked();
    cx.update(|_, cx| view.update(cx, |d, cx| d.apply_transform(Some(Edit::Reset), cx)));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn zoom_map_tracks_the_image_and_clamps_to_its_edges(cx: &mut TestAppContext) {
    use gpui::{point, px, MouseButton, MouseDownEvent, MouseUpEvent};
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 1);
    cx.simulate_keystrokes("home enter = = = = =");
    cx.run_until_parked();
    let position = cx.update(|w, cx| {
        let d = view.read(cx);
        assert_eq!(d.image_size, Some((16., 23.)));
        let (_, h, _) = d.viewport(w);
        point(px(15.), px(h - 15.))
    });
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        ..Default::default()
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        ..Default::default()
    });
    cx.update(|w, cx| {
        let d = view.read(cx);
        let (width, height, _) = d.viewport(w);
        let fit = (width / 16.).min(height / 23.) * d.zoom;
        let max_x = ((16. * fit - width) * 0.5).max(0.);
        let max_y = ((23. * fit - height) * 0.5).max(0.);
        assert!((f32::from(d.pan.x) - max_x).abs() < 0.1);
        assert!((f32::from(d.pan.y) + max_y).abs() < 0.1);
    });
}

#[gpui_kit::test]
fn short_filtered_feeds_load_without_wheel_and_pause_on_no_matches(cx: &mut TestAppContext) {
    use super::Feed;
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 2);
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            d.browser.feed = Some(Feed::Following);
            d.browser.next = Some("next".into());
            d.set_auto(true, cx);
            d.prepare_tiles(0..1, 8, cx);
            assert!(
                d.browser.pending,
                "one partial row fits without a scrollbar"
            );
            d.offline();
            d.browser.feed = Some(Feed::Search(Default::default()));
            d.browser.next = Some("cursor".into());
            d.hits = Default::default();
            d.browser.auto = true;
            for _ in 0..3 {
                d.page_published(false);
                assert!(d.browser.auto);
                d.page_published(true);
            }
            for _ in 0..3 {
                d.page_published(false);
            }
            d.check_pagination(0, cx);
            assert!(!d.browser.auto && !d.browser.pending);
            assert!(
                d.browser.next.is_some(),
                "manual continuation stays available"
            );
            d.set_auto(true, cx);
            assert!(
                d.browser.pending,
                "an empty filtered result has no row callback"
            );
            d.offline();
        })
    });
}

#[gpui_kit::test]
fn continuous_load_can_stop_before_the_next_request(cx: &mut TestAppContext) {
    use super::Feed;
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 10);
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            d.browser.feed = Some(Feed::Search(Default::default()));
            d.browser.next = Some("next".into());
            d.browser.pending = true;
            d.toggle_load_all(cx);
            assert!(d.browser.load_all);
            d.browser.pending = false;
            d.check_pagination(100, cx);
            d.toggle_load_all(cx);
            d.check_pagination(0, cx);
            assert!(!d.browser.pending && !d.browser.auto && !d.browser.load_all);
        });
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(!d.browser.pending && d.notice.is_empty());
    });
}

#[gpui_kit::test]
fn page_append_filters_and_sorts_all_results_before_publishing(cx: &mut TestAppContext) {
    use super::{Feed, Library, Scope};
    use pixiv_manager::{search::Catalog, test_util::mock_illust};
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 3);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            d.browser.feed = Some(Feed::Following);
            d.spec.scope = Scope::Combined;
            d.restore_query("views:>150 -is:ai order:views".into(), w, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            assert_eq!(d.hits.iter().map(|h| h.key.id).collect::<Vec<_>>(), [3, 2]);
            let mut data = Library::default();
            data.catalog = Catalog::new(vec![], (1..=6).map(mock_illust).collect(), &data.index);
            d.incoming = Some(std::sync::Arc::new(data));
            d.refresh(cx);
            assert_eq!(d.hits.len(), 2);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert_eq!(
            d.hits.iter().map(|h| h.key.id).collect::<Vec<_>>(),
            [6, 4, 3, 2]
        );
    });
}

#[gpui_kit::test]
fn image_tag_can_change_library_scope_or_prefill_pixiv(cx: &mut TestAppContext) {
    use super::{editor::Panel, viewer::TagTarget, Scope};
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 3);
    cx.update(|w, cx| {
        view.update(cx, |d, cx| {
            let tag = pixivj_rs::model::Tag {
                name: "blue hair".into(),
                translated_name: None,
            };
            d.viewer = Some((0, 0));
            d.search_tag(tag.clone(), TagTarget::Library(Scope::Extra), w, cx);
            assert!(d.viewer.is_none() && d.spec.scope == Scope::Extra);
            assert_eq!(d.input.read(cx).value(), "#blue_hair");
            d.search_tag(tag, TagTarget::Pixiv, w, cx);
            assert!(d.editor.panel == Some(Panel::Pixiv));
            assert!(d.pixiv.request.is_none() && d.browser.feed.is_none());
            assert_eq!(d.input.read(cx).value(), "#blue_hair");
        });
    });
}

#[gpui_kit::test]
#[ignore = "synthetic gallery redraw and queue timings"]
fn desktop_workload(cx: &mut TestAppContext) {
    use std::time::Instant;
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 100);
    for n in [0, 1_000, 10_000, 100_000] {
        cx.update(|_, cx| {
            view.update(cx, |d, cx| {
                d.gallery.selection.extend(1..=n);
                std::sync::Arc::make_mut(&mut d.browser.marks).extend((1..=n).map(|id| (id, true)));
                d.browser
                    .downloads
                    .extend((1..=n).map(|id| (id, Default::default())));
                cx.notify();
            })
        });
        cx.run_until_parked();
        let hits = cx.update(|_, cx| view.read(cx).gallery.hits);
        let mut samples = vec![];
        for _ in 0..31 {
            let start = Instant::now();
            cx.update(|w, _| w.refresh());
            cx.run_until_parked();
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        let rendered = cx.update(|_, cx| view.read(cx).gallery.hits) - hits;
        println!(
            "{n} entries per set, median redraw {:?}, {rendered} tile hits",
            samples[15]
        );
        assert!(rendered >= 31);
    }
    for n in [1000, 10_000, 50_000] {
        let mut q = pixiv_manager::io::library::DownloadQueue::default();
        let start = Instant::now();
        super::options::queue_works(&mut q, 1..=n);
        println!("queue {n} {:?}", start.elapsed());
        assert_eq!(q.remaining.len(), n as usize);
    }
}

#[test]
fn queue_batch_preserves_order_and_skips_existing_and_failed_ids() {
    let mut queue = pixiv_manager::io::library::DownloadQueue::default();
    queue.enqueue(2);
    queue.enqueue(4);
    queue.mark_failed(4);
    for _ in 0..2 {
        super::options::queue_works(&mut queue, [3, 2, 3, 4, 1].into_iter());
    }
    assert_eq!(queue.remaining, [2, 3, 1]);
    assert_eq!(queue.failed, [4]);
    assert_eq!(queue.total, 4);
}

#[gpui_kit::test]
fn queued_save_releases_replaced_library(cx: &mut TestAppContext) {
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 5);
    let previous = cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            let previous = std::sync::Arc::downgrade(&d.library);
            d.browser.active.extend(90..102);
            d.action(0, 0, super::feeds::Action::Download, cx);
            assert!(d.browser.busy(5));
            d.replace_library(Default::default());
            cx.notify();
            previous
        })
    });
    cx.run_until_parked();
    assert!(previous.upgrade().is_none());
}

#[gpui_kit::test]
fn stalled_transfer_and_viewer_close(cx: &mut TestAppContext) {
    use std::sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    };
    let (view, cx) = window(cx);
    let _files = seed(&view, cx, 3);
    cx.simulate_keystrokes("home enter");
    cx.run_until_parked();
    let fraction = Arc::new(AtomicU32::new(0));
    cx.update(|_, cx| {
        view.update(cx, |d, cx| {
            assert!(!d.pages.read(cx).is_empty());
            d.browser.loading = Some(fraction.clone());
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |d, _| {
            assert!(!d.sample_transfers());
            assert_eq!(d.browser.displayed_progress.get(&3), Some(&0.));
        })
    });
    fraction.store(0.5f32.to_bits(), Ordering::Relaxed);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(110));
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(view.read(cx).browser.displayed_progress.get(&3), Some(&0.5)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let d = view.read(cx);
        assert!(d.pages.read(cx).is_empty());
        assert!(d.preloaded.is_empty());
        assert!(d.browser.displayed_progress.is_empty());
        assert_eq!(Arc::strong_count(&fraction), 1);
    });
}
