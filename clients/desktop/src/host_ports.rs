//! The web servers on a board's host, for the pages that this app draws of a board opened over SSH: while
//! a page needs `http://localhost:3000`, port 3000 of this machine leads to the host's, through an `ssh -L`
//! of its own. It is there for this machine alone, and never in place of a server that this machine has.

use super::{Link, Relay, TransportError, client_link::Pusher, io_error, relay::MACHINE};
use smol::{
    Timer,
    channel::{self, Receiver, Sender},
    future,
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::TcpStream,
};
use std::{
    collections::HashMap,
    future::Future,
    io,
    net::{Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// How many ports lead to hosts at once.
const MOST: usize = 16;
/// How long a port leads there after the last page that needed it.
const GRACE: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(60) };
/// How long a page waits for a host that is away, and for a connection that opens no port.
const PATIENCE: Duration = if cfg!(test) { Duration::from_millis(600) } else { Duration::from_secs(20) };
/// A connection that lasted this long was a good one: the next failure starts the delays over.
const SETTLED: Duration = Duration::from_secs(30);
const QUITS: &str = "the app quits";

/// The port that `url` names on the machine that asks for it. None below 1024: those are the system's.
pub fn local_port(url: &str) -> Option<u16> {
    let (scheme, rest) = url.split_once("://")?;
    let place = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?.to_ascii_lowercase();
    let (host, port) = place.rsplit_once(':')?;
    let web = ["http", "https", "ws", "wss"].iter().any(|known| scheme.eq_ignore_ascii_case(known));
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0") || host.ends_with(".localhost");
    port.parse().ok().filter(|port| web && local && *port >= 1024)
}

/// The ports of this machine that lead to the hosts of boards.
#[derive(Clone, Default)]
pub struct HostPorts(Arc<Mutex<Table>>);

#[derive(Default)]
struct Table {
    /// The connections of the boards that the app has open.
    links: Vec<Pusher>,
    ports: HashMap<u16, Port>,
    /// The hosts that are this machine.
    own: Vec<Link>,
    stopped: bool,
}

struct Port {
    link: Link,
    /// The board of each page that needs it.
    needs: Vec<String>,
    /// The board of the last page that did.
    last: String,
    leads: Leads,
    /// Why the host took a connection no further.
    refused: Option<String>,
    /// Somebody waits for it though it last led nowhere.
    asked: Sender<()>,
    /// Who needs it, or which boards are connected, changed.
    turned: Sender<()>,
    /// Closes with it.
    over: Receiver<()>,
}

enum Leads {
    /// To the host in a moment, which closes these.
    Soon(Vec<Sender<()>>),
    There,
    /// To a server of this machine.
    Here,
    Nowhere(String),
}

/// A page's need of a port, for as long as it is held.
pub struct Hold {
    ports: HostPorts,
    port: u16,
    board: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(port) = self.ports.table().ports.get_mut(&self.port)
            && let Some(at) = port.needs.iter().position(|board| *board == self.board)
        {
            port.last = port.needs.swap_remove(at);
            let _ = port.turned.try_send(());
        }
    }
}

/// What a page that asks for a port gets.
enum Seat {
    /// It asks this machine, as ever.
    Elsewhere,
    Taken { waits: Option<Receiver<()>>, hold: Hold },
    /// Once the page of another host that had it has let go.
    After(Receiver<()>),
}

impl HostPorts {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `link` serves its board from now on, until it closes.
    pub fn attached(&self, link: &Pusher) {
        let table = &mut *self.table();
        table.links.retain(|link| !link.is_closed());
        table.links.push(link.clone());
        for port in table.ports.values() {
            let _ = port.turned.try_send(());
        }
    }

    /// Whether the pages of a board on `link` are shown what its host serves.
    pub fn follows(link: &Link) -> bool {
        matches!(link, Link::Relay(relay) if relay.ssh_endpoint().is_some())
    }

    /// Whether a page of a board on `link` cannot simply ask this machine for `port`.
    pub fn concerns(&self, link: &Link, port: u16) -> bool {
        Self::follows(link) || self.table().ports.contains_key(&port)
    }

    /// Has `port` lead to the host of a page's board, and waits until it does. None for a page that asks this
    /// machine, as those of its own boards do.
    pub async fn open(&self, link: &Link, board: &str, port: u16) -> Result<Option<Hold>, String> {
        loop {
            match self.seat(link, board, port)? {
                Seat::Elsewhere => return Ok(None),
                Seat::After(over) => drop(over.recv().await),
                Seat::Taken { mut waits, hold } => loop {
                    if let Some(waits) = waits {
                        let _ = waits.recv().await;
                    }
                    match self.table().ports.get_mut(&port).map(|port| &mut port.leads) {
                        Some(Leads::There | Leads::Here) => return Ok(Some(hold)),
                        Some(Leads::Nowhere(why)) => return Err(why.clone()),
                        Some(Leads::Soon(waiting)) => waits = Some(wait(waiting)),
                        None => return Err(QUITS.into()),
                    }
                },
            }
        }
    }

    fn seat(&self, link: &Link, board: &str, port: u16) -> Result<Seat, String> {
        let table = &mut *self.table();
        let follows = Self::follows(link);
        if table.stopped && follows {
            return Err(QUITS.into());
        }
        let known = table.ports.get(&port);
        if known.is_some_and(|known| known.link != *link && matches!(known.leads, Leads::Here)) || known.is_none() && !follows {
            return Ok(Seat::Elsewhere);
        }
        let full = known.is_none() && table.ports.len() >= MOST;
        let other = match known {
            Some(known) => Some(known).filter(|known| known.link != *link),
            None if full => table.ports.values().min_by_key(|port| port.needs.len()),
            None => None,
        };
        if let Some(other) = other {
            if !other.needs.is_empty() {
                return Err(if full {
                    format!("{MOST} ports lead to hosts already")
                } else {
                    format!("port {port} leads to another board's host")
                });
            }
            let over = other.over.clone();
            table.ports.values_mut().filter(|port| port.over.same_channel(&over)).for_each(Port::end);
            return Ok(Seat::After(over));
        }
        let entry = table.ports.entry(port).or_insert_with(|| {
            let (asked, asks) = channel::bounded(1);
            let (turned, turns) = channel::bounded(1);
            let (ends, over) = channel::bounded(1);
            let Link::Relay(relay) = link else { unreachable!("only a board over SSH is followed") };
            let relay = relay.forwarding(port).expect("it is one over SSH");
            let work = self.clone().run(port, relay, asks, turns);
            smol::spawn(async move {
                work.await;
                drop(ends);
            }).detach();
            Port {
                link: link.clone(), needs: Vec::new(), last: String::new(), leads: Leads::Soon(Vec::new()), refused: None,
                asked, turned, over,
            }
        });
        entry.needs.push(board.to_owned());
        entry.refused = None;
        let _ = entry.turned.try_send(());
        let waits = match &mut entry.leads {
            Leads::There => None,
            Leads::Soon(waiting) => Some(wait(waiting)),
            leads => {
                let mut waiting = Vec::new();
                let waits = wait(&mut waiting);
                *leads = Leads::Soon(waiting);
                let _ = entry.asked.try_send(());
                Some(waits)
            }
        };
        Ok(Seat::Taken { waits, hold: Hold { ports: self.clone(), port, board: board.to_owned() } })
    }

    /// Why the host took the last connection to `port` no further, if it did not.
    pub fn refusal(&self, port: u16) -> Option<String> {
        self.table().ports.get(&port)?.refused.clone()
    }

    /// Ends all of them, and resolves once no process of theirs is left.
    pub fn stop(&self) -> impl Future<Output = ()> + use<> {
        let table = &mut *self.table();
        table.stopped = true;
        table.links.clear();
        let over: Vec<_> = table.ports.values_mut().map(|port| {
            port.end();
            port.over.clone()
        }).collect();
        async move {
            for over in over {
                let _ = over.recv().await;
            }
        }
    }

    async fn run(self, port: u16, relay: Relay, asked: Receiver<()>, turned: Receiver<()>) {
        let mut failures = 0;
        while self.goes_on(port) {
            let started = Instant::now();
            let led = if self.link(port).is_some() {
                self.lead(port, &relay, &asked, &turned).await
            } else {
                let late = async {
                    Timer::after(PATIENCE).await;
                    self.turn(port, Leads::Nowhere("the board's host is away".into()));
                    asked.recv().await
                };
                let _ = future::or(turned.recv(), late).await;
                Ok(())
            };
            if started.elapsed() >= SETTLED {
                failures = 0;
            }
            let Err(error) = led else { continue };
            self.turn(port, Leads::Nowhere(match error {
                TransportError::RelayEnded { said: Some(said), .. } => said,
                error => error.to_string(),
            }));
            let pause = Timer::after(Duration::from_secs(1 << failures.min(5)));
            failures += 1;
            let news = future::or(asked.recv(), turned.recv());
            future::or(async { let _ = pause.await; }, async { let _ = news.await; }).await;
        }
    }

    /// Whether somebody still needs `port`, which is nobody's from now on if not.
    fn goes_on(&self, port: u16) -> bool {
        let table = &mut *self.table();
        let Some(known) = table.ports.get_mut(&port) else { return false };
        if table.stopped || known.needs.is_empty() {
            table.ports.remove(&port);
            return false;
        }
        if !matches!(known.leads, Leads::Soon(_)) {
            known.leads = Leads::Soon(Vec::new());
        }
        true
    }

    fn turn(&self, port: u16, leads: Leads) {
        if let Some(port) = self.table().ports.get_mut(&port) {
            port.leads = leads;
        }
    }

    /// The connection of a board whose page needs `port`, or was the last to.
    fn link(&self, port: u16) -> Option<Pusher> {
        let table = self.table();
        let port = table.ports.get(&port)?;
        table.links.iter().find(|link| {
            let needs = if port.needs.is_empty() { std::slice::from_ref(&port.last) } else { &port.needs };
            !link.is_closed() && *link.host() == port.link && needs.iter().any(|board| board == link.board())
        }).cloned()
    }

    /// Resolves once the boards whose pages need `port` are away, or no page has needed it for a while.
    async fn needless(&self, port: u16, turned: &Receiver<()>) {
        while let Some(link) = self.link(port) {
            let idle = self.table().ports.get(&port).is_none_or(|port| port.needs.is_empty());
            let rests = async {
                if !idle {
                    future::pending::<()>().await;
                }
                Timer::after(GRACE).await;
                true
            };
            let news = future::or(link.closed(), async { let _ = turned.recv().await; });
            if future::or(rests, async { news.await; false }).await {
                return;
            }
        }
    }

    /// The host that `port` is to lead to is this machine.
    fn own(&self, port: u16) {
        let table = &mut *self.table();
        table.own.extend(table.ports.get(&port).map(|port| port.link.clone()));
    }

    /// Whether the host that `port` is to lead to is this machine.
    fn is_own(&self, port: u16) -> bool {
        let table = self.table();
        table.ports.get(&port).is_some_and(|port| table.own.contains(&port.link))
    }

    /// Has `port` lead to the host until that is needless, and fails if it ends before.
    async fn lead(&self, port: u16, relay: &Relay, asked: &Receiver<()>, turned: &Receiver<()>) -> Result<(), TransportError> {
        while self.is_own(port) || answers(port).await {
            self.turn(port, Leads::Here);
            if future::or(async { self.needless(port, turned).await; true }, async { let _ = asked.recv().await; false }).await {
                return Ok(());
            }
        }
        let here = this_machine().await;
        relay.run_heard(|pipe| async move {
            let mut pipe = BufReader::new(pipe);
            let leads = async {
                let mut there = String::new();
                let said = async { pipe.read_line(&mut there).await };
                let late = async { Timer::after(PATIENCE).await; Err(io::ErrorKind::TimedOut.into()) };
                if future::or(said, late).await? == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                if here.as_deref() == Some(there.trim()) {
                    // The port would lead to itself, and each connection make the next.
                    self.own(port);
                    return Ok(());
                }
                if !answers(port).await {
                    return Err(io::ErrorKind::AddrNotAvailable.into());
                }
                self.turn(port, Leads::There);
                while matches!(pipe.read(&mut [0; 64]).await, Ok(1..)) {}
                Err(io::ErrorKind::UnexpectedEof.into())
            };
            future::or(async { self.needless(port, turned).await; Ok(()) }, leads).await.map_err(io_error("reach the board's host"))
        }, |said| self.heard(port, said)).await
    }

    /// `ssh` says why a connection got no further on the host, which whoever made it only sees end.
    fn heard(&self, port: u16, said: &[u8]) {
        let said = String::from_utf8_lossy(said);
        let why = if said.contains("open failed: administratively prohibited") {
            "the host does not allow port forwarding".to_owned()
        } else if let Some((_, why)) = said.rsplit_once("open failed: connect failed: ") {
            why.lines().next().unwrap_or_default().trim().to_lowercase()
        } else {
            return;
        };
        if let Some(port) = self.table().ports.get_mut(&port) {
            port.refused = Some(why);
        }
    }
}

impl Port {
    /// Has it end now rather than after a while.
    fn end(&mut self) {
        self.last.clear();
        let _ = self.turned.try_send(());
    }
}

fn wait(waiting: &mut Vec<Sender<()>>) -> Receiver<()> {
    let (send, wait) = channel::bounded(1);
    waiting.push(send);
    wait
}

/// What [`MACHINE`] says here. None where no host can be this machine.
async fn this_machine() -> Option<String> {
    if !cfg!(unix) {
        return None;
    }
    let said = smol::unblock(|| std::process::Command::new("/bin/sh").args(["-c", MACHINE]).output()).await.ok()?;
    Some(String::from_utf8(said.stdout).ok()?.trim().to_owned()).filter(|said| !said.is_empty())
}

/// Whether something on this machine takes connections at `port`.
async fn answers(port: u16) -> bool {
    let (four, six) = future::zip(TcpStream::connect((Ipv4Addr::LOCALHOST, port)), TcpStream::connect((Ipv6Addr::LOCALHOST, port))).await;
    four.is_ok() || six.is_ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs, net::TcpListener, os::unix::fs::PermissionsExt, path::PathBuf,
        sync::{LazyLock, atomic::{AtomicU16, Ordering}},
    };

    #[test]
    fn only_a_loopback_address_with_a_port_of_no_system_service_is_the_hosts() {
        for (url, port) in [
            ("http://localhost:3000", Some(3000)),
            ("http://LOCALHOST:3000/a?b=http://x:1#c", Some(3000)),
            ("https://app.localhost:8443/", Some(8443)),
            ("http://127.0.0.1:5173/", Some(5173)),
            ("http://[::1]:5173/", Some(5173)),
            ("http://0.0.0.0:8000", Some(8000)),
            ("ws://localhost:24678/", Some(24678)),
            ("http://localhost:1024/", Some(1024)),
            ("http://localhost:1023/", None),
            ("http://localhost/", None),
            ("http://localhost:99999/", None),
            ("http://localhost.example.com:3000/", None),
            ("http://localhost:3000@example.com/", None),
            ("http://localhost:3000@example.com:8080/", None),
            ("http://example.com:3000/localhost:3000", None),
            ("http://notlocalhost:3000/", None),
            ("http://192.168.1.4:3000/", None),
            ("ftp://localhost:3000/", None),
            ("about:blank", None),
        ] {
            assert_eq!(local_port(url), port, "{url}");
        }
    }

    /// An `ssh` that notes each of its runs, and leads nowhere by itself: it waits until the test has opened the
    /// port. With a file `own` it is one to this machine, and with `says` it fails.
    struct Ssh(tempfile::TempDir);

    impl Ssh {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let script = format!(r#"#!/bin/sh
cd {}
echo "$$ $*" >> runs
[ ! -e says ] || {{ cat says >&2; exit 255; }}
if [ -e own ]; then for command; do :; done; exec sh -c "$command"; fi
while [ ! -e open.$$ ]; do sleep .01; done
echo elsewhere
exec cat
"#, dir.path().display());
            fs::write(dir.path().join("ssh"), script).unwrap();
            fs::set_permissions(dir.path().join("ssh"), fs::Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }

        fn host(&self, name: &str) -> Link {
            Link::Relay(Relay::ssh(self.file("ssh").to_str().unwrap(), name, None).unwrap())
        }

        /// The process and the arguments of each run.
        fn runs(&self) -> Vec<(i32, String)> {
            let runs = fs::read_to_string(self.file("runs")).unwrap_or_default();
            runs.lines().map(|run| run.split_once(' ').unwrap()).map(|(pid, args)| (pid.parse().unwrap(), args.to_owned())).collect()
        }

        /// The processes that are there.
        fn alive(&self) -> Vec<i32> {
            // SAFETY: signal 0 only asks whether there is such a process.
            self.runs().into_iter().map(|(pid, _)| pid).filter(|pid| unsafe { libc::kill(*pid, 0) } == 0).collect()
        }
    }

    async fn until(what: &str, mut there: impl FnMut() -> bool) {
        for _ in 0..1000 {
            if there() {
                return;
            }
            Timer::after(Duration::from_millis(5)).await;
        }
        panic!("{what}");
    }

    /// One that no other test has, and that the system gives nobody by itself.
    fn free_port() -> u16 {
        static NEXT: LazyLock<AtomicU16> = LazyLock::new(|| AtomicU16::new(20_000 + (std::process::id() % 10_000) as u16));
        std::iter::repeat_with(|| NEXT.fetch_add(1, Ordering::Relaxed))
            .find(|port| TcpListener::bind(("127.0.0.1", *port)).map(close).is_ok()).unwrap()
    }

    /// Until nothing answers there: a process that another test starts now has the socket too, until its program runs.
    fn close(listener: TcpListener) {
        let at = listener.local_addr().unwrap();
        drop(listener);
        while std::net::TcpStream::connect(at).is_ok() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Opens `port` as `ssh` would, once that runs for the `run`th time.
    async fn led(ssh: &Ssh, ports: &HostPorts, link: &Link, port: u16, run: usize) -> (Hold, TcpListener) {
        let listens = async {
            until("no ssh runs", || ssh.runs().len() == run).await;
            let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
            fs::write(ssh.file(&format!("open.{}", ssh.runs()[run - 1].0)), "").unwrap();
            listener
        };
        future::zip(async { ports.open(link, "brd_a", port).await.unwrap().unwrap() }, listens).await
    }

    #[test]
    fn a_port_leads_to_the_host_for_as_long_as_a_page_of_a_connected_board_needs_it() {
        smol::block_on(async {
            let ssh = Ssh::new();
            let (ports, link, port) = (HostPorts::default(), ssh.host("devbox"), free_port());
            let (board, connected) = Pusher::fake(link.clone(), "brd_a");
            ports.attached(&board);
            let (hold, listener) = led(&ssh, &ports, &link, port, 1).await;
            let args = ssh.runs().remove(0).1;
            assert!(args.contains(&format!(" -L 127.0.0.1:{port}:localhost:{port} -L [::1]:{port}:localhost:{port} -T ")), "{args}");
            assert!(args.contains("-o ControlPath=none") && args.contains("-o BatchMode=yes") && args.contains(" -- devbox /bin/sh "), "{args}");
            let second = ports.open(&link, "brd_a", port).await.unwrap();
            drop(hold);
            Timer::after(2 * GRACE).await;
            assert_eq!((ssh.alive().len(), ssh.runs().len()), (1, 1), "a page still needs it");
            drop(second);
            let third = ports.open(&link, "brd_a", port).await.unwrap();
            Timer::after(2 * GRACE).await;
            assert_eq!(ssh.runs().len(), 1, "the next page came at once");
            assert_eq!(ssh.alive().len(), 1);

            // The board's connection is lost, and comes back.
            close(listener);
            drop(connected);
            until("ssh outlives the board's connection", || ssh.alive().is_empty()).await;
            let (board, _connected) = Pusher::fake(link.clone(), "brd_a");
            ports.attached(&board);
            let (fourth, _listener) = led(&ssh, &ports, &link, port, 2).await;
            drop((third, fourth));
            until("ssh outlives the last page", || ssh.alive().is_empty()).await;
            until("the port is still somebody's", || ports.table().ports.is_empty()).await;
            assert_eq!(ssh.runs().len(), 2);
        });
    }

    #[test]
    fn a_page_is_shown_no_server_but_the_one_that_its_board_means() {
        smol::block_on(async {
            let ssh = Ssh::new();
            let (ports, link, other, port) = (HostPorts::default(), ssh.host("devbox"), ssh.host("other"), free_port());
            let own = Link::Relay(Relay::command("relay").unwrap());
            let boards = [&link, &other].map(|link| Pusher::fake(link.clone(), "brd_a"));
            boards.iter().for_each(|(board, _)| ports.attached(board));
            assert!(ports.open(&own, "brd_a", port).await.unwrap().is_none());
            assert!(ssh.runs().is_empty());
            let (hold, listener) = led(&ssh, &ports, &link, port, 1).await;
            for link in [&other, &own] {
                assert!(ports.open(link, "brd_a", port).await.is_err_and(|why| why.contains("another board's host")));
            }
            // The next board gets it as soon as no page needs it.
            close(listener);
            drop(hold);
            let (_hold, _listener) = led(&ssh, &ports, &other, port, 2).await;
            assert!(ssh.runs()[1].1.contains(" -- other "));
            assert_eq!(ssh.alive(), [ssh.runs()[1].0]);
            ports.stop().await;
            assert!(ssh.alive().is_empty(), "ssh outlives the app");
            assert_eq!(ports.open(&link, "brd_a", port).await.err().unwrap(), QUITS);
        });
    }

    #[test]
    fn a_server_of_this_machine_keeps_its_port_and_no_host_takes_them_all() {
        smol::block_on(async {
            let ssh = Ssh::new();
            let (ports, link) = (HostPorts::default(), ssh.host("devbox"));
            let (board, _connected) = Pusher::fake(link.clone(), "brd_a");
            ports.attached(&board);
            let servers: Vec<_> = (0..=MOST).map(|_| TcpListener::bind("127.0.0.1:0").unwrap()).collect();
            let port = |server: &TcpListener| server.local_addr().unwrap().port();
            let mut held = Vec::new();
            for server in &servers[..MOST] {
                held.push(ports.open(&link, "brd_a", port(server)).await.unwrap().unwrap());
            }
            let one_more = || ports.open(&link, "brd_a", port(&servers[MOST]));
            assert!(one_more().await.is_err_and(|why| why.contains("16 ports")));
            held.pop();
            assert!(one_more().await.unwrap().is_some());
            assert!(ssh.runs().is_empty(), "a port that is taken was asked for");
        });
    }

    /// `ssh` to this machine would lead a port to itself, and one connection there would make another without end.
    #[test]
    fn no_port_leads_to_this_machine() {
        smol::block_on(async {
            let ssh = Ssh::new();
            fs::write(ssh.file("own"), "").unwrap();
            let (ports, link) = (HostPorts::default(), ssh.host("localhost"));
            let (board, _connected) = Pusher::fake(link.clone(), "brd_a");
            ports.attached(&board);
            for port in [free_port(), free_port()] {
                assert!(ports.open(&link, "brd_a", port).await.unwrap().is_some());
                assert_eq!((ssh.runs().len(), ssh.alive().len()), (1, 0));
            }
        });
    }

    #[test]
    fn a_port_that_leads_nowhere_says_why() {
        smol::block_on(async {
            let ssh = Ssh::new();
            let (ports, link, port) = (HostPorts::default(), ssh.host("devbox"), free_port());
            assert_eq!(ports.open(&link, "brd_a", port).await.err().unwrap(), "the board's host is away");
            assert!(ssh.runs().is_empty(), "a host is asked without its board");
            let (board, _connected) = Pusher::fake(link.clone(), "brd_a");
            ports.attached(&board);
            fs::write(ssh.file("says"), "Welcome\nPermission denied (publickey).\n").unwrap();
            assert_eq!(ports.open(&link, "brd_a", port).await.err().unwrap(), "Permission denied (publickey).");
            fs::remove_file(ssh.file("says")).unwrap();
            let run = ssh.runs().len() + 1;
            let (_hold, _listener) = led(&ssh, &ports, &link, port, run).await;
            assert_eq!(ports.refusal(port), None);
            for (said, why) in [
                ("channel 2: open failed: connect failed: Connection refused\r\n", "connection refused"),
                ("channel 2: open failed: administratively prohibited: open failed\r\n", "the host does not allow port forwarding"),
                ("bind [::1]:3000: Cannot assign requested address\r\n", "the host does not allow port forwarding"),
            ] {
                ports.heard(port, said.as_bytes());
                assert_eq!(ports.refusal(port).as_deref(), Some(why), "{said}");
            }
        });
    }
}
