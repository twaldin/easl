//! What the work panel shows from a board's host. `~/.config/easl/work.json` there names commands that
//! print sections of work: to-dos, pull requests, tickets, whatever its user follows. The commands run
//! on that host, only while the panel is open, and end with it.

use super::live::before_deadline;
use super::preview::{Media, media};
use super::{CodeHost, Link, Relay, TransportError, io_error};
use crate::model::rfc3339;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::SharedString;
use serde::{Deserialize, Deserializer, de};
use smol::{
    Timer,
    channel::{self, Receiver, Sender},
    future,
    io::{self, AsyncReadExt, AsyncWriteExt},
};
use std::{
    collections::HashMap,
    future::Future,
    process::ExitStatus,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(20);
const LOGIN_LIMIT: Duration = Duration::from_secs(5);
/// How long past its limit a command on another host has to say that it ran out of time.
const SLACK: Duration = Duration::from_secs(5);
/// How long an action still has once the panel has closed: one that the user asked for goes through.
const LAST: Duration = Duration::from_secs(5);
const OUTPUT: usize = 1 << 20;
/// The most rows a section keeps, those inside groups included.
const ROWS: usize = 200;
/// The most rows of a section inside an item.
const PART: usize = 100;
const TEXT: usize = 500;
/// The most that an item says.
const SAID: usize = 2000;
const FEEDS: usize = 16;
const DEPTH: usize = 3;
const EVERY: u64 = 10;
/// How often `work.json` is read again. The helper takes it as a sign of life too.
const CONFIG: Duration = Duration::from_secs(10);

/// Runs the rest of its arguments in the home directory, with the `PATH` `$1` if it is not empty, for
/// a [`JOB`].
const RUN: &str = r#"cd 2>/dev/null
[ -z "$1" ] || PATH=$1
export PATH
shift
exec "$@" </dev/null"#;
/// [`RUN`] on this machine, in a process group that the relay ends. If the viewer dies first, its end
/// of stdin closes, and the group ends itself.
const RUN_HERE: &str = r#"exec 3<&0
(read -r _ <&3; sleep 1; kill -s KILL 0) >/dev/null 2>&1 &
cd 2>/dev/null
[ -z "$1" ] || PATH=$1
export PATH
shift
"$@" </dev/null 3<&-"#;
/// The login shell's `PATH`: SSH gives a command only the system's.
const LOGIN: &str = r#"exec "${SHELL:-/bin/sh}" -lc 'printf "\036%s\036" "$PATH"'"#;
/// The home directory on a line of its own, then the file.
const READ_CONFIG: &str = r#"printf '%s\n' "$HOME"
file=$HOME/.config/easl/work.json
[ ! -e "$file" ] || exec cat "$file""#;

/// Runs one command at the far end of an SSH link, as the leader of a process group of its own: its
/// output in base64, on lines short enough to stay whole among other commands' lines, then how it
/// ended. `$2` seconds later at most, it and all that it started are killed.
const JOB: &str = r#"id=$1 limit=$2
shift 2
exec 4>&1
send() { base64 | tr -d '\n' | fold -w 480 | awk -v head="easl $id $1 " '{ print head $0; fflush() }' >&4; }
(sleep "$limit"; printf 'easl %s t\n' "$id" >&4; kill -s KILL 0) &
{ { "$@"; printf '\n\036%s' "$?"; } 2>&3 3>&- 4>&- | head -c 1048640 | send o; } 3>&1 >/dev/null | tail -c 400 | send e
printf 'easl %s .\n' "$id" >&4
kill -s KILL 0"#;
/// The helper at the far end of an SSH link: starts a [`JOB`] for each line it reads, `ID LIMIT 'IDS
/// THAT ENDED' COMMAND…`. When its input ends it kills what still runs. When it hears nothing for a
/// minute, as after a viewer's machine lost its network, it ends by itself.
const HELPER: &str = r#"job=$1 live= watch=
nl='
'
cd 2>/dev/null
if command -v setsid >/dev/null 2>&1; then lead=setsid; else lead=; set -m; fi
over() { kill -s KILL -- "-$1" "$1" 2>/dev/null; }
while IFS= read -r line; do
  eval "set -- $line"
  id=$1 limit=$2 ended=$3 kept=
  shift 3
  for one in $live; do
    case " $ended " in
      *" $one "*) eval "wait \"\$pid$one\"; unset pid$one" ;;
      *) kept="$kept $one" ;;
    esac
  done 2>/dev/null
  live="$kept $id"
  $lead /bin/sh -c "$job" easl "$id" "$limit" "$@" </dev/null &
  eval "pid$id=\$!"
  if [ -n "$watch" ]; then over "$watch"; wait "$watch"; fi 2>/dev/null
  $lead /bin/sh -c 'sleep 60; kill -s TERM "$1"' easl $$ </dev/null >/dev/null 2>&1 &
  watch=$!
done
for id in $live; do eval "over \"\$pid$id\""; done
[ -z "$watch" ] || over "$watch""#;

const PULLS: &str = "query{viewer{pullRequests(states:OPEN,first:100,orderBy:{field:UPDATED_AT,direction:DESC}){totalCount nodes{number title url isDraft updatedAt reviewDecision mergeable repository{nameWithOwner} commits(last:1){nodes{commit{statusCheckRollup{state}}}}}}}}";

/// In the order that rows go by it: what waits on the user first, what is over last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkState {
    NeedsYou,
    Failed,
    Working,
    /// On something other than the user, such as checks.
    Waiting,
    Ready,
    Done,
    /// Also a state this version does not know.
    #[default]
    #[serde(other)]
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct WorkProgress {
    pub done: u32,
    pub total: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct WorkAction {
    pub label: SharedString,
    #[serde(deserialize_with = "command")]
    pub command: Arc<[String]>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct WorkItem {
    pub id: SharedString,
    pub title: SharedString,
    #[serde(default)]
    pub state: WorkState,
    #[serde(default)]
    pub status: Option<SharedString>,
    #[serde(default)]
    pub detail: Option<SharedString>,
    #[serde(default)]
    pub project: Option<SharedString>,
    /// Since when it is so, when it last did something, or when it is due: seconds since 1970.
    #[serde(default, deserialize_with = "seconds")]
    pub at: Option<i64>,
    /// When it began, for what goes on. Its row keeps its place by this while `at` moves.
    #[serde(default, deserialize_with = "seconds")]
    pub since: Option<i64>,
    #[serde(default)]
    pub progress: Option<WorkProgress>,
    /// A few words each, below the title.
    #[serde(default)]
    pub facts: Vec<SharedString>,
    /// What it last said, which its open row shows.
    #[serde(default)]
    pub said: Option<SharedString>,
    /// What it was asked to do, which its open row shows.
    #[serde(default)]
    pub task: Option<SharedString>,
    #[serde(default)]
    pub url: Option<SharedString>,
    /// An object on a board.
    #[serde(default)]
    pub object: Option<SharedString>,
    /// Files on the board's host. A path that is not whole counts from the board's folder.
    #[serde(default)]
    pub image: Option<SharedString>,
    #[serde(default)]
    pub video: Option<SharedString>,
    #[serde(default)]
    pub copy: Option<SharedString>,
    #[serde(default)]
    pub steps: Vec<SharedString>,
    #[serde(default)]
    pub actions: Vec<WorkAction>,
    /// What a group holds.
    #[serde(default, deserialize_with = "shared")]
    pub items: Vec<Arc<WorkItem>>,
    /// What it is made of, such as its tasks, by kind. They are no rows of the section that it is in.
    #[serde(default)]
    pub sections: Vec<WorkSection>,
}

impl WorkItem {
    /// Whether its row opens to show more rows or text.
    pub fn folds(&self) -> bool {
        !self.items.is_empty() || !self.sections.is_empty() || self.says().is_some() || self.task.is_some()
    }

    /// What it said, if its row does not show that already.
    pub fn says(&self) -> Option<&SharedString> {
        self.said.as_ref().filter(|said| **said != self.title && self.detail.as_ref() != Some(said))
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkSection {
    pub id: SharedString,
    #[serde(default)]
    pub title: SharedString,
    #[serde(default)]
    pub total: usize,
    /// When its source was last read.
    #[serde(default, deserialize_with = "seconds")]
    pub as_of: Option<i64>,
    /// Why its source could not be read since.
    #[serde(default)]
    pub error: Option<SharedString>,
    #[serde(default, deserialize_with = "shared")]
    pub items: Vec<Arc<WorkItem>>,
}

/// A command that prints sections, by which a feed is known too.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct WorkFeed {
    #[serde(deserialize_with = "command")]
    pub run: Arc<[String]>,
    #[serde(default = "minute")]
    every: u64,
    /// Whether it is the built-in one, which lists the user's pull requests with `gh`.
    #[serde(skip)]
    pulls: bool,
}

/// An action of a row, run once. Whatever becomes of it, nothing runs it again.
pub struct WorkAct {
    pub ticket: u64,
    /// The feed that the row came from, which is read again after it.
    pub feed: Arc<[String]>,
    /// Empty if it has run already, and only the reading is left.
    pub command: Arc<[String]>,
}

#[derive(Debug, PartialEq)]
pub enum WorkUpdate {
    /// The feeds that `work.json` names now, or why it cannot be read.
    Feeds(Result<Vec<WorkFeed>, String>),
    Read { feed: Arc<[String]>, sections: Result<Vec<WorkSection>, String> },
    /// An action failed, or it is done and its feed has been read since.
    Acted { ticket: u64, outcome: Result<(), String> },
}

fn minute() -> u64 {
    60
}

fn command<'de, D: Deserializer<'de>>(from: D) -> Result<Arc<[String]>, D::Error> {
    let argv = Vec::<String>::deserialize(from)?;
    if argv.first().is_none_or(String::is_empty) || argv.iter().any(|word| word.contains('\0')) {
        return Err(de::Error::custom("a command names no program"));
    }
    Ok(argv.into())
}

fn seconds<'de, D: Deserializer<'de>>(from: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<String>::deserialize(from)?.as_deref().and_then(rfc3339))
}

fn shared<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<Arc<WorkItem>>, D::Error> {
    Ok(Vec::<WorkItem>::deserialize(from)?.into_iter().map(Arc::new).collect())
}

fn one_line(text: &mut SharedString) {
    if text.len() > TEXT || text.contains(char::is_control) {
        let cut = text.trim().chars().take(TEXT).map(|c| if c.is_control() { ' ' } else { c });
        *text = cut.collect::<String>().into();
    }
}

/// Keeps the lines of `text`, for a paragraph.
fn lines(text: &mut SharedString) {
    let kept = text.chars().filter(|c| *c == '\n' || !c.is_control());
    *text = kept.take(SAID).collect::<String>().trim().to_owned().into();
}

/// The folders on the host that a feed's paths count from.
#[derive(Clone, Copy, Default)]
struct Folders<'a> {
    /// What the feed says it is. Without it they count from the board's, which only the panel knows.
    root: Option<&'a str>,
    home: Option<&'a str>,
}

impl Folders<'_> {
    /// Where the picture or video `path` is, or None if it is another file. The panel reads these, and the
    /// desktop's own viewer may open them, which would run some other files.
    fn file(self, path: &SharedString, kind: Media) -> Option<SharedString> {
        if path.contains(char::is_control) || media(path) != Some(kind) {
            return None;
        }
        if path.starts_with('/') {
            return Some(path.clone());
        }
        if path.contains("://") || path.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:")) {
            return None;
        }
        let (folder, path) = match path.strip_prefix("~/") {
            Some(path) => (Some(self.home?), path),
            None => (self.root, &**path),
        };
        let mut parts = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                // It would leave the folder.
                ".." => {
                    parts.pop()?;
                }
                part => parts.push(part),
            }
        }
        let path = parts.join("/");
        Some(match folder {
            Some(folder) => format!("{}/{path}", folder.trim_end_matches('/')).into(),
            None => path.into(),
        })
    }
}

/// Keeps `items` to what a row can show and to `left` rows in all, and returns how many leaves they
/// held before. `inside` tells that they are in a section of an item: such items have no sections.
fn tidy(items: &mut Vec<Arc<WorkItem>>, left: &mut usize, depth: usize, inside: bool, folders: Folders) -> usize {
    let mut leaves = 0;
    items.retain_mut(|item| {
        let item = Arc::get_mut(item).expect("a new item has one owner");
        let kept = *left > 0;
        *left -= usize::from(kept);
        one_line(&mut item.title);
        for text in [&mut item.status, &mut item.detail, &mut item.project] {
            text.iter_mut().for_each(one_line);
            text.take_if(|text| text.is_empty());
        }
        for text in [&mut item.said, &mut item.task] {
            text.iter_mut().for_each(lines);
            text.take_if(|text| text.is_empty());
        }
        item.facts.iter_mut().for_each(one_line);
        item.facts.retain(|fact| !fact.is_empty());
        item.steps.truncate(ROWS);
        item.steps.iter_mut().for_each(one_line);
        item.actions.iter_mut().for_each(|action| one_line(&mut action.label));
        for (path, kind) in [(&mut item.image, Media::Image), (&mut item.video, Media::Video)] {
            *path = path.take().and_then(|path| folders.file(&path, kind));
        }
        item.url.take_if(|url| !(url.starts_with("https://") || url.starts_with("http://")));
        if item.items.is_empty() {
            leaves += 1;
        } else if depth == 0 {
            leaves += item.items.len();
            item.items.clear();
        } else {
            leaves += tidy(&mut item.items, left, depth - 1, inside, folders);
        }
        if inside {
            item.sections.clear();
        }
        item.sections.retain_mut(|section| {
            tidy_section(section, PART, true, folders);
            section.total > 0 || section.error.is_some()
        });
        kept
    });
    leaves
}

fn tidy_section(section: &mut WorkSection, rows: usize, inside: bool, folders: Folders) {
    let leaves = tidy(&mut section.items, &mut { rows }, DEPTH, inside, folders);
    section.total = section.total.max(leaves);
    one_line(&mut section.title);
    if section.title.is_empty() {
        section.title = section.id.clone();
    }
    section.error.iter_mut().for_each(one_line);
    // An age is shown only beside an error. Without one it would make every read a change.
    if section.error.is_none() {
        section.as_of = None;
    }
}

/// Whether `folder` is one on its own, wherever the board's is.
fn whole(folder: &str) -> bool {
    folder.starts_with('/') && !folder.contains(char::is_control)
}

fn invalid(error: serde_json::Error) -> String {
    format!("Not readable: {error}")
}

fn read_feeds(bytes: &[u8]) -> Result<Vec<WorkFeed>, String> {
    #[derive(Default, Deserialize)]
    struct Config {
        #[serde(default)]
        feeds: Vec<WorkFeed>,
    }
    let config: Config = match bytes.trim_ascii() {
        [] => Config::default(),
        bytes => serde_json::from_slice(bytes).map_err(|error| format!("work.json: {error}"))?,
    };
    let mut feeds: Vec<WorkFeed> = Vec::new();
    for mut feed in config.feeds {
        feed.every = feed.every.max(EVERY);
        if feeds.len() < FEEDS && feeds.iter().all(|known| known.run != feed.run) {
            feeds.push(feed);
        }
    }
    if feeds.is_empty() {
        let run = ["gh", "api", "graphql", "-f", &format!("query={PULLS}")].map(str::to_owned);
        feeds.push(WorkFeed { run: run.into(), every: minute(), pulls: true });
    }
    Ok(feeds)
}

/// What a feed printed, on a host whose home directory is `home`.
fn read_sections(bytes: &[u8], home: Option<&str>) -> Result<Vec<WorkSection>, String> {
    #[derive(Deserialize)]
    struct Output {
        version: u32,
        #[serde(default)]
        root: Option<String>,
        sections: Vec<WorkSection>,
    }
    let output: Output = serde_json::from_slice(bytes).map_err(invalid)?;
    if output.version != 1 {
        return Err(format!("Version {} is newer than this app", output.version));
    }
    let folders = Folders { root: output.root.as_deref().filter(|root| whole(root)), home };
    let mut sections = output.sections;
    for section in &mut sections {
        tidy_section(section, ROWS, false, folders);
    }
    Ok(sections)
}

/// GitHub's answer to [`PULLS`] as a section with a group for each repository.
fn read_pulls(bytes: &[u8]) -> Result<Vec<WorkSection>, String> {
    use WorkState::*;
    #[derive(Deserialize)]
    struct Answer { data: Data }
    #[derive(Deserialize)]
    struct Data { viewer: User }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct User { pull_requests: Pulls }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Pulls { total_count: usize, nodes: Vec<Pull> }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Pull {
        number: u64,
        title: String,
        url: SharedString,
        is_draft: bool,
        updated_at: String,
        review_decision: Option<String>,
        mergeable: String,
        repository: Repository,
        commits: Commits,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Repository { name_with_owner: SharedString }
    #[derive(Deserialize)]
    struct Commits { nodes: Vec<Head> }
    #[derive(Deserialize)]
    struct Head { commit: Commit }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Commit { status_check_rollup: Option<Rollup> }
    #[derive(Deserialize)]
    struct Rollup { state: String }

    let answer: Answer = serde_json::from_slice(bytes).map_err(invalid)?;
    let pulls = answer.data.viewer.pull_requests;
    let mut groups: Vec<WorkItem> = Vec::new();
    for pull in pulls.nodes {
        let checks = pull.commits.nodes.first().and_then(|head| Some(head.commit.status_check_rollup.as_ref()?.state.as_str()));
        let (state, status) = match (checks, pull.review_decision.as_deref()) {
            (Some("FAILURE" | "ERROR"), _) => (Failed, "checks failed"),
            _ if pull.mergeable == "CONFLICTING" => (Failed, "conflicts"),
            (_, Some("CHANGES_REQUESTED")) => (NeedsYou, "changes requested"),
            (Some("PENDING" | "EXPECTED"), _) => (Waiting, "checks running"),
            _ if pull.is_draft => (Idle, "draft"),
            (_, Some("REVIEW_REQUIRED")) => (Waiting, "needs review"),
            (_, Some("APPROVED")) => (Ready, "approved"),
            (Some("SUCCESS"), _) => (Ready, "checks passed"),
            _ => (Idle, "no checks"),
        };
        let repository = pull.repository.name_with_owner;
        let item = Arc::new(WorkItem {
            id: format!("pr:{repository}#{}", pull.number).into(),
            title: format!("#{} {}", pull.number, pull.title).into(),
            state,
            status: Some(status.into()),
            at: rfc3339(&pull.updated_at),
            url: Some(pull.url),
            ..WorkItem::default()
        });
        let group = match groups.iter().position(|group| group.title == repository) {
            Some(index) => &mut groups[index],
            None => {
                groups.push(WorkItem {
                    id: format!("repo:{repository}").into(), title: repository, state: Idle, ..WorkItem::default()
                });
                groups.last_mut().unwrap()
            }
        };
        group.state = group.state.min(state);
        group.items.push(item);
    }
    let mut items = groups.into_iter().map(Arc::new).collect();
    tidy(&mut items, &mut { ROWS }, DEPTH, false, Folders::default());
    Ok(vec![WorkSection {
        id: "prs".into(), title: "Pull requests".into(), total: pulls.total_count, as_of: None, error: None, items,
    }])
}

/// Why a command failed, in one short line: the last one it wrote to stderr, else how it ended.
fn refusal(status: Option<i32>, said: Option<&str>, program: &str) -> String {
    let said = said.map(str::trim).filter(|said| !said.is_empty());
    match (status, said) {
        (Some(127), _) => format!("{program}: not found"),
        (_, Some(said)) => said.chars().take(TEXT).collect(),
        (Some(status), None) => format!("Exit {status}"),
        (None, None) => "Host disconnected".into(),
    }
}

fn too_late(within: Duration) -> String {
    format!("No answer in {} s", within.as_secs())
}

fn too_long() -> String {
    "Output is over 1 MB".into()
}

struct Order {
    within: Duration,
    /// The command, quoted for the helper's shell.
    words: String,
    program: String,
    reply: Sender<Result<Vec<u8>, String>>,
}

/// A command that runs at the far end of the link.
struct Job {
    order: Order,
    output: Vec<u8>,
    said: Vec<u8>,
}

impl Job {
    fn end(self, timed_out: bool) {
        let split = self.output.windows(2).rposition(|bytes| bytes == b"\n\x1e");
        let result = match split {
            _ if timed_out => Err(too_late(self.order.within)),
            Some(end) if end <= OUTPUT => match std::str::from_utf8(&self.output[end + 2..]).unwrap_or_default() {
                "0" => {
                    let mut output = self.output;
                    output.truncate(end);
                    Ok(output)
                }
                status => {
                    let said = String::from_utf8_lossy(&self.said);
                    Err(refusal(status.parse().ok(), said.lines().rfind(|line| !line.trim().is_empty()), &self.order.program))
                }
            },
            _ => Err(too_long()),
        };
        let _ = self.order.reply.try_send(result);
    }
}

type Jobs = Mutex<HashMap<u64, Job>>;

/// Runs the helper over `relay` until `stop` or `late` closes or the link ends, and holds `alive` meanwhile.
async fn help(relay: Relay, orders: Receiver<Order>, late: Receiver<()>, stop: Receiver<()>, alive: Sender<()>) {
    let jobs = Jobs::default();
    let result = relay
        .run(|pipe| async {
            let (mut reader, mut writer) = io::split(pipe);
            let ended = Mutex::new(String::new());
            let write = async {
                let mut id = 0_u64;
                while let Ok(order) = orders.recv().await {
                    id += 1;
                    let done = std::mem::take(&mut *ended.lock().unwrap());
                    let line = format!("{id} {} '{done}' {}\n", order.within.as_secs(), order.words);
                    jobs.lock().unwrap().insert(id, Job { order, output: Vec::new(), said: Vec::new() });
                    writer.write_all(line.as_bytes()).await.map_err(io_error("run command"))?;
                    writer.flush().await.map_err(io_error("run command"))?;
                }
                Ok(())
            };
            let read = async {
                let (mut chunk, mut lines) = (vec![0; 16 * 1024], Vec::new());
                loop {
                    let n = reader.read(&mut chunk).await.map_err(io_error("run command"))?;
                    if n == 0 {
                        return Err(io_error("run command")(io::ErrorKind::UnexpectedEof.into()));
                    }
                    lines.extend_from_slice(&chunk[..n]);
                    let Some(whole) = lines.iter().rposition(|&byte| byte == b'\n') else {
                        if lines.len() > 64 * 1024 {
                            return Err(TransportError::InvalidReply("the host wrote something else"));
                        }
                        continue;
                    };
                    for line in lines[..whole].split(|&byte| byte == b'\n') {
                        take(line, &mut jobs.lock().unwrap(), &mut ended.lock().unwrap());
                    }
                    lines.drain(..=whole);
                }
            };
            let stopped = async {
                let _ = future::or(stop.recv(), late.recv()).await;
                Ok(())
            };
            future::or(stopped, future::or(write, read)).await
        })
        .await;
    orders.close();
    let said = match &result {
        Err(TransportError::RelayEnded { said, .. }) => said.as_deref(),
        _ => None,
    };
    let waiting = jobs.into_inner().unwrap().into_values().map(|job| job.order);
    let refused = refusal(None, said, "");
    for order in waiting.chain(std::iter::from_fn(|| orders.try_recv().ok())) {
        let _ = order.reply.try_send(Err(refused.clone()));
    }
    drop(alive);
}

/// Takes one `easl ID KIND DATA` line of the helper's. Whatever else a login prints is not for us.
fn take(line: &[u8], jobs: &mut HashMap<u64, Job>, ended: &mut String) {
    let Some((id, kind, data)) = std::str::from_utf8(line).ok().and_then(|line| {
        let (id, rest) = line.strip_prefix("easl ")?.split_once(' ')?;
        let (kind, data) = rest.split_once(' ').unwrap_or((rest, ""));
        Some((id.parse::<u64>().ok()?, kind, data))
    }) else {
        return;
    };
    if matches!(kind, "." | "t") {
        if let Some(job) = jobs.remove(&id) {
            job.end(kind == "t");
            *ended += &format!(" {id}");
        }
    } else if let Some(job) = jobs.get_mut(&id) {
        let into = if kind == "o" { &mut job.output } else { &mut job.said };
        if into.len() <= OUTPUT + 64 {
            let _ = STANDARD.decode_vec(data, into);
        }
    }
}

struct Helper {
    orders: Sender<Order>,
    /// Closes when an order gets no answer in time, which ends the helper and its link.
    late: Sender<()>,
}

/// The commands of a feed, on the board's host.
#[derive(Clone)]
struct Commands {
    host: CodeHost,
    /// The helper's queue, once a command has started it. Unused where the host is this machine.
    helper: Arc<Mutex<Option<Helper>>>,
    path: Arc<OnceLock<String>>,
    /// The host's home directory, known once `work.json` has been read.
    home: Arc<OnceLock<String>>,
    /// Closes with the panel, which ends every command.
    stop: Receiver<()>,
    /// Held by all that runs.
    alive: Sender<()>,
}

impl Commands {
    /// What `argv` writes to stdout, or why there is none.
    async fn run(&self, argv: &[String], within: Duration) -> Result<Vec<u8>, String> {
        let args: Vec<&str> = std::iter::once(self.path.get().map_or("", String::as_str))
            .chain(argv.iter().map(String::as_str))
            .collect();
        if self.host.here() { self.here(&args, within).await } else { self.there(&args, within).await }
    }

    async fn script(&self, script: &str, within: Duration) -> Result<Vec<u8>, String> {
        self.run(&["/bin/sh", "-c", script].map(str::to_owned), within).await
    }

    async fn here(&self, args: &[&str], within: Duration) -> Result<Vec<u8>, String> {
        local_output(self.host.command(RUN_HERE, args), args[1], &self.stop, within).await
    }

    async fn there(&self, args: &[&str], within: Duration) -> Result<Vec<u8>, String> {
        let mut words = String::new();
        for word in ["/bin/sh", "-c", RUN, "easl"].iter().chain(args) {
            // The helper reads its input by lines.
            for (at, line) in word.split('\n').enumerate() {
                words += if at == 0 { "" } else { r#""$nl""# };
                words += &Relay::quoted(line);
            }
            words.push(' ');
        }
        let (reply, answer) = channel::bounded(1);
        let helper = self.send(Order { within, words, program: args[1].into(), reply });
        let answered = async { answer.recv().await.unwrap_or_else(|_| Err(refusal(None, None, ""))) };
        let late = async {
            Timer::after(within + SLACK).await;
            // The order may still be on its way over a link that stalls. It must not run once this has said that it
            // failed: the user may press the button again.
            helper.close();
            Err(too_late(within))
        };
        future::or(answered, late).await
    }

    /// Gives `order` to the helper, or to a new one if there is none or its link has ended. Returns that one's `late`.
    fn send(&self, order: Order) -> Sender<()> {
        let mut helper = self.helper.lock().unwrap();
        let order = match &*helper {
            Some(Helper { orders, late }) if !late.is_closed() => match orders.try_send(order) {
                Ok(()) => return late.clone(),
                Err(refused) => refused.into_inner(),
            },
            _ => order,
        };
        let (orders, queue) = channel::unbounded();
        let _ = orders.try_send(order);
        let (late, ends) = channel::bounded(1);
        *helper = Some(Helper { orders, late: late.clone() });
        smol::spawn(help(self.host.command(HELPER, &[JOB]), queue, ends, self.stop.clone(), self.alive.clone())).detach();
        late
    }
}

async fn local_output(relay: Relay, program: &str, stop: &Receiver<()>, within: Duration) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let into = &mut output;
    let ended = relay.run(|pipe| async move {
        let read = async {
            pipe.take(OUTPUT as u64 + 1).read_to_end(into).await.map_err(io_error("run command"))?;
            // The relay only includes the process's status when the reader returns an error.
            Err(TransportError::Unsent)
        };
        let stopped = async {
            let _ = stop.recv().await;
            Ok(())
        };
        future::or(stopped, before_deadline(Instant::now() + within, "run command", read)).await
    }).await;
    let (source, exit, said) = match ended {
        Ok(()) => return Err(refusal(None, None, "")),
        Err(TransportError::RelayEnded { source, exit, said }) => (*source, exit, said),
        Err(source) => (source, None, None),
    };
    match (source, exit) {
        (TransportError::Io { source, .. }, _) if source.kind() == io::ErrorKind::TimedOut => Err(too_late(within)),
        (TransportError::Unsent, _) if output.len() > OUTPUT => Err(too_long()),
        (TransportError::Unsent, None) => Ok(output),
        (TransportError::Unsent, Some(exit)) => Err(refusal(Some(code(exit)), said.as_deref(), program)),
        (error, _) => Err(error.to_string()),
    }
}

fn code(exit: ExitStatus) -> i32 {
    exit.code().unwrap_or(1)
}

enum Done {
    Path,
    Config(Result<Vec<u8>, String>),
    Read(Arc<[String]>, Result<Vec<WorkSection>, String>),
    Acted(WorkAct, Result<(), String>),
}

/// A feed, when it is read next, and the actions that wait for that.
struct Turn {
    feed: WorkFeed,
    /// None while it is read.
    due: Option<Instant>,
    /// Something changed while it was read: read it again.
    again: bool,
    /// Actions that ended before this reading started, and since.
    reading: Vec<u64>,
    waiting: Vec<u64>,
}

impl Turn {
    fn new(feed: WorkFeed, now: Instant) -> Self {
        Self { feed, due: Some(now), again: false, reading: Vec::new(), waiting: Vec::new() }
    }

    fn hurry(&mut self, now: Instant) {
        match &mut self.due {
            Some(due) => *due = now,
            None => self.again = true,
        }
    }

    fn start(&mut self, now: Instant) -> bool {
        let starts = self.due.is_some_and(|due| due <= now);
        if starts {
            self.due = None;
            self.reading = std::mem::take(&mut self.waiting);
        }
        starts
    }

    /// Nothing reads it any more: the actions that waited for that.
    fn settled(self) -> impl Iterator<Item = u64> {
        self.reading.into_iter().chain(self.waiting)
    }

    /// The reading ended: the actions that it was for.
    fn ended(&mut self, now: Instant) -> Vec<u64> {
        let wait = if std::mem::take(&mut self.again) { Duration::ZERO } else { Duration::from_secs(self.feed.every) };
        self.due = Some(now + wait);
        std::mem::take(&mut self.reading)
    }
}

/// Runs one user-confirmed command with the same limits and host as Work panel actions.
pub async fn run_host_command(link: &Link, argv: &[String]) -> Result<String, String> {
    let (_program, _args) = argv.split_first().filter(|(program, _)| !program.is_empty()).ok_or("No program to run.")?;
    #[cfg(windows)]
    if matches!(link, Link::Relay(relay) if relay.local_socket().is_some()) {
        let (_open, stop) = channel::bounded(1);
        let bytes = local_output(Relay::local_program(_program, _args), _program, &stop, LIMIT).await?;
        return command_text(bytes);
    }
    let host = CodeHost::of(link).ok_or("This connection cannot run commands.")?;
    let (open, stop) = channel::bounded(1);
    let (alive, gone) = channel::bounded::<()>(1);
    let commands = Commands { host, helper: Arc::default(), path: Arc::default(), home: Arc::default(), stop, alive };
    Work::Path.run(&commands).await;
    let result = commands.run(argv, LIMIT).await;
    drop(open);
    drop(commands);
    let _ = gone.recv().await;
    result.and_then(command_text)
}

fn command_text(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| "Command did not return UTF-8 text.".into())
}

/// Reads `work.json` on `link`'s host and runs what it names, until `acts` closes. It resolves once
/// every process that it started has ended. None over a custom relay, which runs no commands.
pub fn follow_work(
    link: &Link, acts: Receiver<WorkAct>, updates: Sender<WorkUpdate>,
) -> Option<impl Future<Output = ()> + Send + use<>> {
    let host = CodeHost::of(link)?;
    Some(async move {
        let (open, stop) = channel::bounded(1);
        let (alive, gone) = channel::bounded::<()>(1);
        let commands = Commands { host, helper: Arc::default(), path: Arc::default(), home: Arc::default(), stop, alive };
        follow(&commands, acts, updates).await;
        drop(open);
        drop(commands);
        let _ = gone.recv().await;
    })
}

async fn follow(commands: &Commands, acts: Receiver<WorkAct>, updates: Sender<WorkUpdate>) {
    enum Next {
        Act(Option<WorkAct>),
        Done(Done),
        Due,
    }
    let (ended, endings) = channel::unbounded();
    let start = |work: Work| {
        let (commands, ended) = (commands.clone(), ended.clone());
        smol::spawn(async move {
            let _ = ended.try_send(work.run(&commands).await);
        })
        .detach();
    };
    start(Work::Path);
    let mut turns: Vec<Turn> = Vec::new();
    let mut config = None;
    let mut config_due = Some(Instant::now());
    let mut found_path = false;
    let mut acting = Vec::new();
    // A row waits for each action until this has told how it ended.
    let acted = |ticket, outcome| drop(updates.try_send(WorkUpdate::Acted { ticket, outcome }));
    loop {
        let now = Instant::now();
        if config_due.is_some_and(|due| due <= now) {
            config_due = None;
            start(Work::Config);
        }
        if found_path {
            for turn in &mut turns {
                if turn.start(now) {
                    start(Work::Read(turn.feed.clone()));
                }
            }
        }
        let due = turns.iter().filter(|_| found_path).filter_map(|turn| turn.due).chain(config_due).min();
        let timer = async {
            match due {
                Some(due) => drop(Timer::at(due).await),
                None => future::pending().await,
            }
            Next::Due
        };
        let act = async { Next::Act(acts.recv().await.ok()) };
        let done = async { Next::Done(endings.recv().await.expect("this loop holds a sender")) };
        let update = match future::or(act, future::or(done, timer)).await {
            Next::Act(None) => break,
            Next::Act(Some(act)) => {
                acting.push(act.ticket);
                start(Work::Act(act));
                continue;
            }
            Next::Due => continue,
            Next::Done(Done::Path) => {
                found_path = true;
                continue;
            }
            Next::Done(Done::Config(read)) => {
                let now = Instant::now();
                config_due = Some(now + CONFIG);
                if config.as_ref() == Some(&read) {
                    continue;
                }
                let feeds = read.clone().and_then(|bytes| read_feeds(&bytes));
                config = Some(read);
                if let Ok(feeds) = &feeds {
                    let mut old = std::mem::take(&mut turns);
                    turns.extend(feeds.iter().map(|feed| {
                        match old.iter().position(|turn| turn.feed.run == feed.run) {
                            Some(index) => Turn { feed: feed.clone(), ..old.swap_remove(index) },
                            None => Turn::new(feed.clone(), now),
                        }
                    }));
                    old.into_iter().flat_map(Turn::settled).for_each(|ticket| acted(ticket, Ok(())));
                }
                WorkUpdate::Feeds(feeds)
            }
            Next::Done(Done::Read(feed, sections)) => {
                let Some(turn) = turns.iter_mut().find(|turn| turn.feed.run == feed) else { continue };
                let settled = turn.ended(Instant::now());
                let _ = updates.try_send(WorkUpdate::Read { feed, sections });
                settled.into_iter().for_each(|ticket| acted(ticket, Ok(())));
                continue;
            }
            Next::Done(Done::Acted(act, outcome)) => {
                acting.retain(|ticket| *ticket != act.ticket);
                let turn = turns.iter_mut().find(|turn| turn.feed.run == act.feed);
                if let Some(turn) = turn {
                    turn.hurry(Instant::now());
                    if outcome.is_ok() {
                        turn.waiting.push(act.ticket);
                        continue;
                    }
                }
                WorkUpdate::Acted { ticket: act.ticket, outcome }
            }
        };
        if updates.try_send(update).is_err() {
            break;
        }
    }
    turns.into_iter().flat_map(Turn::settled).for_each(|ticket| acted(ticket, Ok(())));
    let drained = async {
        while !acting.is_empty() {
            if let Ok(Done::Acted(act, outcome)) = endings.recv().await {
                acting.retain(|ticket| *ticket != act.ticket);
                acted(act.ticket, outcome);
            }
        }
    };
    future::or(drained, async {
        Timer::after(LAST).await;
    })
    .await;
    acting.into_iter().for_each(|ticket| acted(ticket, Err("Stopped".into())));
}

enum Work {
    Path,
    Config,
    Read(WorkFeed),
    Act(WorkAct),
}

impl Work {
    async fn run(self, commands: &Commands) -> Done {
        match self {
            Self::Path => {
                if let Ok(said) = commands.script(LOGIN, LOGIN_LIMIT).await
                    && let Some(path) = said.split(|&byte| byte == 0x1e).nth(1)
                    && let Ok(path) = std::str::from_utf8(path)
                    && !path.is_empty()
                {
                    let _ = commands.path.set(path.into());
                }
                Done::Path
            }
            Self::Config => Done::Config(commands.script(READ_CONFIG, LIMIT).await.map(|mut bytes| {
                let Some(end) = bytes.iter().position(|&byte| byte == b'\n') else { return bytes };
                if let Ok(home) = std::str::from_utf8(&bytes[..end]) && whole(home) {
                    let _ = commands.home.set(home.into());
                }
                bytes.drain(..=end);
                bytes
            })),
            Self::Read(feed) => {
                let read = commands.run(&feed.run, LIMIT).await;
                let sections = match read {
                    // Without a `gh` that is signed in there are no pull requests to show, rather than a failure.
                    Err(error) if feed.pulls && ["gh: not found", "gh auth login", "GH_TOKEN"].iter().any(|sign| error.contains(sign)) => Ok(Vec::new()),
                    read if feed.pulls => read.and_then(|bytes| read_pulls(&bytes)),
                    read => read.and_then(|bytes| read_sections(&bytes, commands.home.get().map(String::as_str))),
                };
                Done::Read(feed.run, sections)
            }
            Self::Act(act) => {
                let outcome = if act.command.is_empty() { Ok(()) } else { commands.run(&act.command, LIMIT).await.map(drop) };
                Done::Acted(act, outcome)
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    #[test]
    fn sections_keep_known_fields_and_drop_what_a_row_cannot_show() {
        let sections = read_sections(
            br#"{"version":1,"host":"h","later":{},"sections":[
                {"id":"tickets","total":7,"asOf":"2026-01-02T03:04:05Z","error":"offline","items":[
                    {"id":"a","title":"First\nline","state":"needs_you","at":"2026-01-02T03:04:05.250Z","url":"javascript:1",
                     "progress":{"done":2,"total":5},"steps":["one"],"more":1,
                     "actions":[{"id":"done","label":"Done","command":["finish","a"]}]},
                    {"id":"b","title":"B","state":"resting","at":"soon","items":[{"id":"c","title":"C","state":"failed"}]}]}]}"#,
            None,
        )
        .unwrap();
        let [section] = &sections[..] else { panic!("{sections:?}") };
        assert_eq!((section.title.as_ref(), section.total, section.as_of), ("tickets", 7, Some(1767323045)));
        let [a, b] = &section.items[..] else { panic!("{section:?}") };
        assert_eq!((a.title.as_ref(), a.state, a.at, a.url.as_ref()), ("First line", WorkState::NeedsYou, Some(1767323045), None));
        assert_eq!(a.actions[0].command[..], ["finish", "a"]);
        assert_eq!((b.state, b.at, b.items[0].state), (WorkState::Idle, None, WorkState::Failed));
    }

    #[test]
    fn an_item_has_sections_of_its_own_but_they_are_no_rows_of_its_section() {
        let sections = read_sections(
            br#"{"version":1,"sections":[{"id":"agents","total":1,"items":[
                {"id":"a","title":"A","state":"working","since":"2026-01-02T03:04:05Z","detail":"Reads","said":" One.\r\nTwo\u0007. ",
                 "facts":["2 subagents",""],"sections":[
                    {"id":"tasks","total":4,"asOf":"2026-01-02T03:04:05Z","items":[
                        {"id":"t","title":"T","state":"working","sections":[{"id":"deeper","items":[{"id":"d","title":"D"}]}]}]},
                    {"id":"commits","title":"Commits","items":[]},
                    {"id":"builds","total":3,"error":"offline","asOf":"2026-01-02T03:04:05Z","items":[]}]},
                {"id":"b","title":"B","detail":"Same.","said":"Same.","items":[
                    {"id":"c","title":"C","sections":[{"id":"tasks","items":[{"id":"t","title":"T"}]}]}]}]}]}"#,
            None,
        )
        .unwrap();
        assert_eq!(sections[0].total, 2);
        let [a, b] = &sections[0].items[..] else { panic!("{sections:?}") };
        assert_eq!((a.since, a.says().map(|said| said.as_ref())), (Some(1767323045), Some("One.\nTwo.")));
        assert_eq!(a.facts, ["2 subagents"]);
        let [tasks, builds] = &a.sections[..] else { panic!("{:?}", a.sections) };
        assert_eq!((tasks.title.as_ref(), tasks.total, tasks.as_of, tasks.items[0].sections.len()), ("tasks", 4, None, 0));
        assert_eq!((builds.total, builds.as_of), (3, Some(1767323045)));
        assert_eq!((b.says(), b.items[0].sections.len()), (None, 1));
    }

    /// The panel reads these files, and hands them to the desktop's own viewer.
    #[test]
    fn a_feed_can_only_open_pictures_and_videos() {
        let refused = [
            "file:///home/a/page.png", "File:/home/a/page.png", "https://example.com/a.png", "/home/a/run.desktop",
            "run.desktop", "/home/a/page.html", "/home/a/png", "/home/a/.png", ".png", "/home/a/a.png\n.desktop", "~/a.png",
            "../a.png", "shots/../../a.png", "",
        ];
        for path in refused {
            for kind in [Media::Image, Media::Video] {
                assert_eq!(Folders::default().file(&path.into(), kind), None, "{path:?}");
            }
        }
        assert_eq!(Folders::default().file(&"/srv/clip.mp4".into(), Media::Image), None);
        assert_eq!(Folders::default().file(&"/srv/a.png".into(), Media::Video), None);
    }

    #[test]
    fn a_feeds_paths_count_from_its_root_or_else_from_the_boards() {
        let files = |root: serde_json::Value| {
            let paths = ["/srv/a b.PNG", "shots/./day 1/../b.png", "~/c.png", "~/../d.png", "../e.png"];
            let items: Vec<_> = paths.iter().map(|path| serde_json::json!({"id": "a", "title": "a", "image": path})).collect();
            let output = serde_json::json!({"version": 1, "root": root, "sections": [{"id": "s", "items": items}]});
            let sections = read_sections(output.to_string().as_bytes(), Some("/home/ann")).unwrap();
            sections[0].items.iter().map(|item| item.image.as_deref().map(str::to_owned)).collect::<Vec<_>>()
        };
        for (root, from_root) in [
            (serde_json::json!("/srv/work/"), "/srv/work/shots/b.png"),
            (serde_json::json!("work"), "shots/b.png"),
            (serde_json::Value::Null, "shots/b.png"),
        ] {
            let paths = [Some("/srv/a b.PNG"), Some(from_root), Some("/home/ann/c.png"), None, None];
            assert_eq!(files(root), paths.map(|path| path.map(str::to_owned)));
        }
    }

    #[test]
    fn a_section_holds_at_most_200_rows_and_still_says_how_many_there_are() {
        let items: Vec<_> = (0..90)
            .map(|n| serde_json::json!({"id": format!("g{n}"), "title": "g", "items": [
                {"id": format!("g{n}a"), "title": "a"}, {"id": format!("g{n}b"), "title": "b"}]}))
            .collect();
        let output = serde_json::json!({"version": 1, "sections": [{"id": "all", "items": items}]});
        let sections = read_sections(output.to_string().as_bytes(), None).unwrap();
        let shown: usize = sections[0].items.iter().map(|group| 1 + group.items.len()).sum();
        assert_eq!((shown, sections[0].total), (200, 180));
    }

    #[test]
    fn pull_requests_are_grouped_by_repository_and_say_what_holds_them() {
        let pull = |number: u32, repository: &str, checks: Option<&str>, review: Option<&str>| {
            serde_json::json!({"number": number, "title": "Change", "url": "https://example.com/1", "isDraft": false,
                "updatedAt": "2026-01-02T03:04:05Z", "reviewDecision": review, "mergeable": "MERGEABLE",
                "repository": {"nameWithOwner": repository},
                "commits": {"nodes": [{"commit": {"statusCheckRollup": checks.map(|state| serde_json::json!({"state": state}))}}]}})
        };
        let answer = serde_json::json!({"data": {"viewer": {"pullRequests": {"totalCount": 130, "nodes": [
            pull(3, "a/one", Some("SUCCESS"), Some("APPROVED")), pull(2, "a/two", Some("PENDING"), None),
            pull(1, "a/one", Some("FAILURE"), Some("APPROVED"))]}}}});
        let sections = read_pulls(answer.to_string().as_bytes()).unwrap();
        assert_eq!(sections[0].total, 130);
        let groups: Vec<_> = sections[0].items.iter().map(|group| (group.title.as_ref(), group.state, group.items.len())).collect();
        assert_eq!(groups, [("a/one", WorkState::Failed, 2), ("a/two", WorkState::Waiting, 1)]);
        assert_eq!(sections[0].items[0].items[1].status.as_deref(), Some("checks failed"));
    }

    #[test]
    fn a_config_names_its_feeds_once_each_and_a_broken_one_says_where() {
        let feeds = read_feeds(br#"{"feeds":[{"run":["feed"],"every":1},{"run":["feed"]},{"run":["other"]}],"x":1}"#).unwrap();
        assert_eq!(feeds.iter().map(|feed| (feed.run[0].as_str(), feed.every)).collect::<Vec<_>>(), [("feed", 10), ("other", 60)]);
        assert!(read_feeds(b"").unwrap()[0].pulls);
        for broken in [&br#"{"feeds":[{"run":[]}]}"#[..], br#"{"feeds":[{"run":"feed --json"}]}"#, b"{"] {
            assert!(read_feeds(broken).unwrap_err().starts_with("work.json: "));
        }
    }

    /// What `test` returns. It fails rather than wait forever for what never comes.
    #[cfg(target_os = "linux")]
    fn soon<T>(test: impl Future<Output = T>) -> T {
        smol::block_on(future::or(test, async {
            Timer::after(Duration::from_secs(60)).await;
            panic!("not done in 60 s")
        }))
    }

    /// An `ssh` that runs its command here, as sshd does: in a session of its own, in `home`. Only Linux has `setsid`.
    fn ssh(home: &Path) -> Link {
        let program = home.join("ssh");
        let script = r#"#!/bin/sh
for command; do :; done
while [ -e "${0%/*}/stall" ]; do sleep .05; done
exec 3<&0
setsid env -i HOME="${0%/*}" PATH=/usr/bin:/bin /bin/sh -c "$command" <&3 3<&- &
exec 3<&-
wait
"#;
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        Link::Relay(Relay::ssh(program.to_str().unwrap(), "host", None).unwrap())
    }

    /// This machine, or the far end of [`ssh`].
    fn host(home: &Path, far: bool) -> Commands {
        let link = if far { ssh(home) } else { Link::Socket("/unused".into()) };
        // Neither ends while a test holds them.
        let (open, stop) = channel::bounded(1);
        let (alive, gone) = channel::bounded(1);
        std::mem::forget((open, gone));
        Commands { host: CodeHost::of(&link).unwrap(), helper: Arc::default(), path: Arc::default(), home: Arc::default(), stop, alive }
    }

    #[test]
    fn a_command_ends_with_its_output_or_one_line_that_says_why_not() {
        for far in [false, cfg!(target_os = "linux")] {
            let home = tempfile::tempdir().unwrap();
            let commands = host(home.path(), far);
            let run = |argv: &[&str], within| {
                let argv: Vec<_> = argv.iter().map(|word| (*word).to_owned()).collect();
                smol::block_on(commands.run(&argv, Duration::from_secs(within)))
            };
            assert_eq!(run(&["/bin/sh", "-c", "printf 'a\n%s' \"$1\"", "sh", "it's\n$HOME"], 20).unwrap(), b"a\nit's\n$HOME", "far: {far}");
            // Each of them ends or begins a line with a quote, or has nothing but one on it.
            for word in ["don't\n", "x'\ny", "'\n'", "\n", "a\n\n'b'\n", "\\\n'\"\n$x `y`\n#"] {
                let said = run(&["printf", "%s.", word], 20).unwrap();
                assert_eq!(String::from_utf8(said).unwrap(), format!("{word}."), "far: {far}");
            }
            assert_eq!(run(&["/bin/sh", "-c", "echo no; echo ' why not ' >&2; exit 3"], 20).unwrap_err(), "why not");
            assert_eq!(run(&["/bin/sh", "-c", "exit 3"], 20).unwrap_err(), "Exit 3");
            assert_eq!(run(&["no-such-program"], 20).unwrap_err(), "no-such-program: not found");
            assert_eq!(run(&["head", "-c", "1048576", "/dev/zero"], 20).unwrap().len(), OUTPUT);
            assert_eq!(run(&["head", "-c", "1048577", "/dev/zero"], 20).unwrap_err(), "Output is over 1 MB");
            assert_eq!(run(&["/bin/sh", "-c", "sleep 600 | cat"], 1).unwrap_err(), "No answer in 1 s");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_whose_answer_was_late_never_runs() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("stall"), "").unwrap();
        let commands = host(home.path(), true);
        let run = |file: &str, within| smol::block_on(commands.run(&["touch", file].map(str::to_owned), Duration::from_secs(within)));
        assert_eq!(run("first", 1).unwrap_err(), "No answer in 1 s");
        fs::remove_file(home.path().join("stall")).unwrap();
        run("second", 20).unwrap();
        assert!(!home.path().join("first").exists());
    }

    /// Its row would else offer to run it once more while it still runs.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_action_that_outlasts_the_panel_still_tells_how_it_ended() {
        let home = tempfile::tempdir().unwrap();
        let at = |name: &str| home.path().join(name);
        fs::create_dir_all(at(".config/easl")).unwrap();
        fs::write(at(".config/easl/work.json"), r#"{"feeds": [{"run": ["false"], "every": 3600}]}"#).unwrap();
        let (send, acts) = channel::unbounded();
        let (updates, seen) = channel::unbounded();
        let work = smol::spawn(follow_work(&ssh(home.path()), acts, updates).unwrap());
        soon(async {
            let command = ["sh", "-c", "touch runs; while ! [ -e go ]; do sleep 0.01; done; echo no >&2; exit 3"].map(str::to_owned).into();
            send.send(WorkAct { ticket: 7, feed: [].into(), command }).await.unwrap();
            while !at("runs").exists() {
                Timer::after(Duration::from_millis(5)).await;
            }
            drop(send);
            fs::write(at("go"), "").unwrap();
            work.await;
        });
        let told: Vec<_> = std::iter::from_fn(|| seen.try_recv().ok()).filter(|update| matches!(update, WorkUpdate::Acted { .. })).collect();
        assert_eq!(told, [WorkUpdate::Acted { ticket: 7, outcome: Err("no".into()) }]);
    }

    /// The host's end of the link is a process of its own there, which only learns of the viewer's by
    /// the end of its input.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_action_runs_once_then_its_feed_is_read_again_and_nothing_outlives_the_panel() {
        let home = tempfile::tempdir().unwrap();
        let at = |name: &str| home.path().join(name);
        fs::create_dir_all(at(".config/easl")).unwrap();
        fs::write(at("title"), "before").unwrap();
        let config = serde_json::json!({"feeds": [
            {"run": ["sh", "-c", r#"printf '{"version":1,"sections":[{"id":"s","title":"%s","items":[{"id":"a","title":"a","image":"~/a.png"}]}]}' "$(cat title)""#], "every": 3600},
            {"run": ["sh", "-c", "echo $$ > stuck; sleep 600 | cat"]}]});
        fs::write(at(".config/easl/work.json"), config.to_string()).unwrap();
        let link = ssh(home.path());
        let (send, acts) = channel::unbounded();
        let (updates, seen) = channel::unbounded();
        let work = smol::spawn(follow_work(&link, acts, updates).unwrap());
        soon(async {
            let WorkUpdate::Feeds(Ok(feeds)) = seen.recv().await.unwrap() else { panic!() };
            let title = |update| match update {
                WorkUpdate::Read { feed, sections: Ok(sections) } if feed == feeds[0].run => {
                    assert_eq!(sections[0].items[0].image.as_deref(), at("a.png").to_str());
                    sections[0].title.clone()
                }
                other => panic!("{other:?}"),
            };
            assert_eq!(title(seen.recv().await.unwrap()), "before");
            let command = ["sh", "-c", "echo x >> ran; echo after > title"].map(str::to_owned).into();
            send.send(WorkAct { ticket: 7, feed: feeds[0].run.clone(), command }).await.unwrap();
            assert_eq!(title(seen.recv().await.unwrap()), "after");
            assert_eq!(seen.recv().await.unwrap(), WorkUpdate::Acted { ticket: 7, outcome: Ok(()) });
            fs::write(at("title"), "later").unwrap();
            send.send(WorkAct { ticket: 8, feed: feeds[0].run.clone(), command: [].into() }).await.unwrap();
            assert_eq!(title(seen.recv().await.unwrap()), "later");
            assert_eq!(seen.recv().await.unwrap(), WorkUpdate::Acted { ticket: 8, outcome: Ok(()) });
            assert_eq!(fs::read_to_string(at("ran")).unwrap(), "x\n");
            let stuck = loop {
                match fs::read_to_string(at("stuck")).unwrap_or_default().trim().parse::<u32>() {
                    Ok(pid) => break pid,
                    Err(_) => drop(Timer::after(Duration::from_millis(5)).await),
                }
            };
            drop(send);
            work.await;
            let running = || fs::read(format!("/proc/{stuck}/cmdline")).is_ok_and(|line| !line.is_empty());
            // It must not outlive the panel.
            while running() {
                Timer::after(Duration::from_millis(5)).await;
            }
        });
    }
}
