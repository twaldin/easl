use super::{Live, Run, World};
use super::super::web_engine::Subframe;
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
pub(in super::super) struct Found {
    pub(in super::super) count: usize,
    pub(in super::super) at: usize,
}

/// A search owns one set of matches across the page and each of Chrome's frame processes.
#[derive(Default)]
pub(super) struct Search {
    owner: u64,
    document: u64,
    query: String,
    scopes: Vec<Scope>,
    count: usize,
    at: usize,
}

struct Scope {
    frame: Option<(Subframe, i64)>,
    first: usize,
    count: usize,
}

impl Live {
    pub(in super::super) async fn find(&self, owner: u64, action: &str, query: &str, step: i64) -> Option<Found> {
        let mut search = self.search.lock().await;
        if owner < search.owner { return None; }
        if action == "close" && owner == search.owner {
            for scope in search.scopes.drain(..) {
                self.find_in(scope.frame.as_ref(), owner, "close", "", None).await;
            }
            self.page.release_subframes();
            search.query.clear();
            search.count = 0;
            return None;
        }
        if action == "close" { return None; }
        let document = self.document();
        if action == "search" || search.owner != owner || search.document != document || search.query != query {
            search.owner = owner;
            search.document = document;
            search.query.clear();
            search.at = 0;
            search.count = 0;
            search.scopes.clear();
            let root = self.find_in(None, owner, "search", query, None).await?;
            search.count = root.count;
            search.scopes.push(Scope { frame: None, first: 0, count: root.count });
            for frame in self.page.subframes().await {
                let Some(context) = self.page.frame_world(&frame).await else { continue };
                let frame = (frame, context);
                if let Some(found) = self.find_in(Some(&frame), owner, "search", query, None).await {
                    let first = search.count;
                    search.scopes.push(Scope { frame: Some(frame), first, count: found.count });
                    search.count += found.count;
                }
            }
            search.query.push_str(query);
            if step < 0 && search.count != 0 { search.at = search.count - 1; }
        } else if search.count != 0 {
            let before = search.at;
            search.at = (before as i64 + step).rem_euclid(search.count as i64) as usize;
            if let Some(scope) = search.scopes.iter().find(|scope| scope.contains(before) && !scope.contains(search.at)) {
                self.find_in(scope.frame.as_ref(), owner, "pick", query, None).await;
            }
        }
        if let Some(scope) = search.scopes.iter().find(|scope| scope.contains(search.at))
            && self.find_in(scope.frame.as_ref(), owner, "pick", query, Some(search.at - scope.first)).await.is_none()
        {
            search.query.clear();
            return None;
        }
        Some(Found { count: search.count, at: if search.count > 0 { search.at + 1 } else { 0 } })
    }

    async fn find_in(&self, frame: Option<&(Subframe, i64)>, owner: u64, action: &str, query: &str, index: Option<usize>) -> Option<Found> {
        let expression = format!("({})({owner},{},{},{})", include_str!("browser_find.js"), json!(action), json!(query), json!(index));
        let value = if let Some((frame, context)) = frame {
            self.page.eval_frame(frame, *context, &expression).await?
        } else {
            self.eval(World::Ours, None, &expression, Run::Copy { awaits: false }, Instant::now() + Duration::from_secs(2)).await.ok()?
        };
        serde_json::from_value(value).ok()
    }
}

impl Scope {
    fn contains(&self, index: usize) -> bool {
        (self.first..self.first + self.count).contains(&index)
    }
}
