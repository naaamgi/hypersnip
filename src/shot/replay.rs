//! Comma and period walk back from the capture that opened this overlay.
//! Keep the live picture and the current picture only. Documents are small
//! enough to keep unsaved changes when the user moves back and forth.
use super::*;
use crate::annot::model::Doc;
use crate::history;
use crate::snip::keys::HistoryKey;
use std::collections::HashMap;

static WRITE_FAILED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub(super) struct Browser {
    ids: Option<Vec<u64>>,
    index: usize, // 0 is the live desktop, 1 is the most recent saved snip
    live: Option<Vec<Source>>,
    drafts: HashMap<usize, Doc>,
    queued: Vec<HistoryKey>,
}

pub(super) fn initial_badge() -> Option<String> {
    WRITE_FAILED.swap(false, Ordering::Relaxed).then(|| crate::text::history_failed().to_owned())
}

pub(super) fn loading(cx: &App) -> bool {
    cx.try_global::<Session>().is_some_and(|s| s.state.read(cx).loading)
}

/// The overlay has closed. Move the document (including undo states) out of it.
/// An instant copy also needs an editable document when opened later.
pub(super) fn take(state: &Entity<State>, region: Rect, limit: usize, cx: &mut App) -> (Vec<Source>, Vec<Monitor>, Option<Doc>) {
    state.update(cx, |s, _| {
        let monitors = s.model.monitors().to_vec();
        let doc = (limit > 0).then(|| s.annot.take().map(|a| a.doc).unwrap_or_else(|| {
            let on = plan::notice_monitor(&region, &monitors);
            Annot::new(region, s.model.limit(), monitors[on].scale).doc
        }));
        (s.sources.clone(), monitors, doc)
    })
}

pub(super) fn save(doc: Option<Doc>, sources: &[Source], limit: usize) {
    if let Some(doc) = doc && let Err(e) = history::save(doc.for_history(), sources, limit) {
        // The normal copy/save has succeeded. Do not report a clipboard failure.
        log::warn!("history write failed: {e}");
        WRITE_FAILED.store(true, Ordering::Relaxed);
    }
}

fn position(mut cursor: usize, count: usize, steps: &[HistoryKey]) -> usize {
    for step in steps {
        cursor = match step {
            HistoryKey::Previous => (cursor + 1).min(count),
            HistoryKey::Next => cursor.saturating_sub(1),
        };
    }
    cursor
}

struct Page {
    ids: Vec<u64>,
    index: usize,
    record: Option<history::Record>,
}

// Only the worker reads the directory or opens a picture. Skip incompatible
// records in this session without deleting them. They may be from another layout.
fn read_page(known: Option<Vec<u64>>, cursor: usize, steps: Vec<HistoryKey>, layout: Vec<Rect>) -> anyhow::Result<Page> {
    let ids = match known {
        Some(ids) => ids,
        None => history::recent()?,
    };
    let target = position(cursor, ids.len(), &steps);
    let mut index = target;
    while index > 0 && index <= ids.len() && index != cursor {
        match history::open(ids[index-1], &layout) {
            Ok(record) => return Ok(Page { ids, index, record: Some(record) }),
            Err(e) => log::warn!("skipping unavailable snip: {e}"),
        }
        if target > cursor { index += 1; } else { index -= 1; }
    }
    if index > ids.len() {
        anyhow::bail!("no earlier compatible snips");
    }
    Ok(Page { ids, index, record: None })
}

pub(super) fn navigate(steps: Vec<HistoryKey>, cx: &mut App) {
    let Some(session) = cx.try_global::<Session>() else { return };
    let state = session.state.clone();
    let st = state.read(cx);
    if steps.is_empty() || st.gif || st.model.dragging() || cx.global::<Settings>().active_history_limit() == 0
        || st.annot.as_ref().is_some_and(|a| a.gesture.active() || a.doc.editing.is_some())
    {
        return;
    }
    if st.loading {
        cx.update_global::<Session, _>(|s, _| s.browser.queued.extend(steps));
        return;
    }
    let layout = st.model.monitors().iter().map(|m| m.rect).collect();
    let (known, cursor) = (session.browser.ids.clone(), session.browser.index);
    if cursor == 0 && steps.iter().all(|step| *step == HistoryKey::Next) {
        return;
    }
    // Keep Enter from reaching the app underneath while a selection is being restored.
    if st.annot.is_none() && let Some(k) = &session._keys && !scripted() {
        k.begin_annotate();
    }
    state.update(cx, |st, cx| {
        st.loading = true;
        st.badge = Some(crate::text::history_loading().to_owned());
        cx.notify();
    });
    let page = crate::blocking::run("hypersnip-replay", move || read_page(known, cursor, steps, layout));
    cx.spawn(async move |cx| {
        let result = page.await;
        cx.update(|cx| {
            // Escape or a second launch may have replaced this overlay while decoding.
            if cx.try_global::<Session>().is_none_or(|s| s.state.entity_id() != state.entity_id()) {
                return;
            }
            let (badge, queued) = cx.update_global::<Session, _>(|session, cx| {
                let browser = &mut session.browser;
                let mut badge = None;
                match result {
                    Some(Ok(page)) => {
                        let count = page.ids.len();
                        browser.ids = Some(page.ids);
                        if page.index != cursor {
                            let (sources, restore) = match page.record {
                                Some(rec) => (rec.sources, Some(rec.doc)),
                                None => (browser.live.take().expect("a previous snip has a live screen"), None),
                            };
                            let doc = browser.drafts.remove(&page.index).or(restore);
                            state.update(cx, |s, _| {
                                if let Some(a) = s.annot.take() {
                                    browser.drafts.insert(cursor, a.doc);
                                }
                                let old = std::mem::replace(&mut s.sources, sources);
                                if cursor == 0 { browser.live = Some(old); }
                                s.annot = doc.map(|doc| {
                                    let mut a = Annot::new(doc.sel, doc.limit, doc.unit);
                                    a.doc = doc;
                                    a.refresh_patches(&s.sources);
                                    a
                                });
                            });
                            browser.index = page.index;
                        }
                        if count == 0 {
                            badge = Some(crate::text::history_unavailable().to_owned());
                        } else if page.index > 0 {
                            badge = Some(format!("‹  ,     {} / {}     .  ›", page.index, count));
                        }
                    }
                    _ => badge = Some(crate::text::history_unavailable().to_owned()),
                }
                (badge, std::mem::take(&mut browser.queued))
            });
            state.update(cx, |s, cx| {
                s.loading = false;
                s.badge = badge;
                cx.notify();
            });
            if cursor != cx.global::<Session>().browser.index {
                sync_bars(&state, cx);
            } else if !is_annotating(cx) && let Some(k) = &cx.global::<Session>()._keys && !scripted() {
                k.end_annotate();
            }
            if !queued.is_empty() { navigate(queued, cx); }
        });
    }).detach();
}

fn scripted() -> bool {
    cfg!(debug_assertions) && std::env::var_os("HYPERSNIP_TEST").is_some()
}

fn sync_bars(state: &Entity<State>, cx: &mut App) {
    let old = cx.update_global::<Session, _>(|s, _| s.annot_bar.take());
    if let Some(h) = old {
        let _ = h.update(cx, |view, window, _| {
            view.release_glass();
            window.remove_window();
        });
    }
    let st = state.read(cx);
    let monitors = st.model.monitors().to_vec();
    if let Some(a) = &st.annot {
        let region = a.doc.sel;
        let on = plan::notice_monitor(&region, &monitors);
        show_annot_bar(state.clone(), region, monitors[on], cx);
        return;
    }
    if let Some(k) = &cx.global::<Session>()._keys && !scripted() { k.end_annotate(); }
    let on = plan::toolbar_monitor(crate::snip::place::cursor(), &monitors);
    let (rect, bar) = selection_bar(state, &monitors, &crate::win::monitors::list(), on, false, cx);
    if let Some((hwnd, h)) = bar {
        cx.update_global::<Session, _>(|s, _| s.toolbar = Some(h));
        crate::snip::place::prepare_small(hwnd);
        crate::snip::place::place_small(hwnd, rect);
        let _ = h.update(cx, |v, window, cx| {
            v.fit(window, cx);
            v.start_glass(cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::position;
    use crate::snip::keys::HistoryKey::{Previous as P, Next as N};

    #[test]
    fn steps_are_ordered_and_never_wrap_across_the_live_screen() {
        assert_eq!(position(0, 0, &[P]), 0);
        assert_eq!(position(0, 3, &[P, P, N]), 1);
        assert_eq!(position(2, 2, &[P, N]), 1);
        assert_eq!(position(1, 3, &[N, N, P]), 1);
        assert_eq!(position(1, 3, &[N]), 0);
    }
}
