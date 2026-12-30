//! Keep painted pages of inactive tabs in this attachment only.
use super::{AttachedWindow, HashSet, Id, Instant, Scene};
use laztty_webview_protocol::{MAX_PAGES, MAX_PIXELS};

struct Hidden {
    id: Id,
    since: Instant,
    pixels: usize,
}

// The oldest hidden page is the least recently visible. Simultaneous hides
// use the stable page ID as a tie breaker. Never evict a visible page.
fn trim(hidden: &mut Vec<Hidden>, visible: usize, removed: &mut Vec<Id>) {
    let mut pixels: usize = hidden.iter().map(|p| p.pixels).sum();
    let slots = MAX_PAGES.saturating_sub(visible);
    if hidden.len() <= slots && pixels <= MAX_PIXELS {
        return;
    }
    hidden.sort_unstable_by_key(|p| std::cmp::Reverse((p.since, p.id)));
    while hidden.len() > slots || pixels > MAX_PIXELS {
        let page = hidden.pop().unwrap();
        pixels -= page.pixels;
        removed.push(page.id);
    }
}

impl AttachedWindow {
    pub(super) fn reconcile_pages(&mut self, next: &Scene, visible: &HashSet<Id>) {
        let now = Instant::now();
        let mut removed = Vec::new();
        let mut hidden = Vec::new();
        let mut leaving = Vec::new();
        for (&id, page) in &mut self.visual.surfaces.pages {
            if visible.contains(&id) {
                page.hidden_since = None;
                continue;
            }
            // A missing placement in a displayed pane is a removal. For an
            // absent pane the bound asset route sends PagePush::Closed when
            // the document or pane goes away. Never pin an unbound request.
            if next.contains(id.0) || next.is_dormant(id.0) || !page.view.has_painted() {
                removed.push(id);
                continue;
            }
            if page.hidden_since.is_none() {
                leaving.push(id);
            }
            hidden.push(Hidden {
                id,
                since: *page.hidden_since.get_or_insert(now),
                pixels: page.view.retained_pixels(),
            });
        }
        let slots = visible.difference(&self.visual.surfaces.failed).count();
        trim(&mut hidden, slots, &mut removed);
        // The last removal decides whether the host is reusable.
        removed.sort_unstable_by_key(|id| self.visual.surfaces.pages[id].view.has_painted());
        for id in removed {
            self.close_surface(id);
        }
        // Stage hides the visual and sends Visible(false) with the new
        // terminal frame. Stop accepting input before that frame arrives.
        for id in leaving {
            self.release_surface_input(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn visible_pages_take_priority_over_least_recently_visible() {
        let now = Instant::now();
        let mut hidden = vec![
            Hidden {
                id: (1, 1),
                since: now + Duration::from_secs(1),
                pixels: 1,
            },
            Hidden {
                id: (2, 2),
                since: now,
                pixels: 1,
            },
        ];
        let mut removed = vec![];
        trim(&mut hidden, MAX_PAGES - 1, &mut removed);
        assert_eq!(removed, [(2, 2)]);
        trim(&mut hidden, MAX_PAGES + 1, &mut removed);
        assert_eq!(removed, [(2, 2), (1, 1)]);
    }

    #[test]
    fn pixel_budget_can_require_multiple_evictions() {
        let since = Instant::now();
        let mut hidden = vec![
            Hidden {
                id: (3, 1),
                since,
                pixels: MAX_PIXELS,
            },
            Hidden {
                id: (2, 1),
                since,
                pixels: 1,
            },
            Hidden {
                id: (1, 1),
                since,
                pixels: 1,
            },
        ];
        let mut removed = vec![];
        trim(&mut hidden, 0, &mut removed);
        assert_eq!(removed, [(1, 1), (2, 1)]);
        assert_eq!(hidden[0].id, (3, 1));
    }
}
