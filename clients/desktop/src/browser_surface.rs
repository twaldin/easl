use super::live::{RELAY_SUBSCRIBE_TIMEOUT, before_deadline};
#[cfg(unix)]
use super::live::{RPC_TIMEOUT, open_socket};
use super::{Link, READ_LIMIT, Reply, TransportError, WireString, check_line, io_error};
use crate::model::parse_object;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use smol::{
    channel::{Receiver, Send, Sender, TrySendError, bounded},
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    future::{Future, pending},
    io,
    pin::{Pin, pin},
    sync::Arc,
    time::{Duration, Instant},
};

#[path = "surface_decode.rs"]
mod surface_decode;
use surface_decode::{Decoder, Format};

const CHUNK: usize = 16 * 1024;
const MAX_REFRESH: usize = 576 * 1024;
const MAX_MOTION: usize = 48 * 1024;
const MAX_IMAGE: usize = 16 * 1024 * 1024;
const MAX_PIXELS: u32 = 4_000_000;
const MAX_EDGE: u32 = 16_384;
const MAX_INTEGER: u64 = 1 << 53;
const MAX_INPUT: usize = 128;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(8);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
// A frame or chunk can precede the reply that released it. Bound replies even on a broken host.
const MAX_PENDING: usize = 4;

type Result<T, E = TransportError> = std::result::Result<T, E>;
type PasteText = Pin<Box<dyn Future<Output = Option<String>> + std::marker::Send>>;

pub enum Input {
    Event(Value),
    Copy(Sender<String>),
    Paste(PasteText),
}

pub struct Picture {
    pub image: Arc<RenderImage>,
    pub size: [f64; 2],
    /// Report whether the backend accepted the frame. Failure ends the stream without an ACK.
    pub painted: Sender<bool>,
}

/// Run on a background executor. The stream owns this connection until the input closes, the
/// host closes the stream, or a protocol error ends it. Signal `Picture::painted` after painting.
pub async fn stream(
    link: &Link,
    board: &str,
    tile: &str,
    scale: f64,
    input: Receiver<Input>,
    sender: Sender<Input>,
    pictures: Sender<Picture>,
) -> Result<()> {
    if board.is_empty() {
        return Err(TransportError::InvalidBoard);
    }
    if !scale.is_finite() || scale <= 0.0 {
        return Err(invalid("invalid requested surface scale"));
    }
    let scale = scale.min(2.0);
    let mut inputs = Inputs::new(&input, &sender);
    if input.is_closed() {
        return Ok(());
    }
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => {
            let Some(socket) = inputs.until(open_socket(socket, RPC_TIMEOUT)).await else {
                return Ok(());
            };
            serve(socket?, board, tile, scale, &mut inputs, &pictures, RPC_TIMEOUT).await
        }
        Link::Relay(relay) => {
            relay
                .run(|pipe| {
                    serve(
                        pipe,
                        board,
                        tile,
                        scale,
                        &mut inputs,
                        &pictures,
                        RELAY_SUBSCRIBE_TIMEOUT,
                    )
                })
                .await
        }
    }
}

async fn serve(
    io: impl AsyncRead + AsyncWrite + Unpin,
    board: &str,
    tile: &str,
    scale: f64,
    input: &mut Inputs<'_>,
    pictures: &Sender<Picture>,
    subscribe_timeout: Duration,
) -> Result<()> {
    let mut wire = Wire::new(io);
    let Some(opened) = input
        .until(wire.open(board, tile, scale, subscribe_timeout))
        .await
    else {
        return Ok(());
    };
    let (stream, early) = opened?;
    let result = Session::default()
        .run(&mut wire, board, &stream, early, input, pictures)
        .await;
    let stopped = wire.stop(&stream).await;
    result.and(stopped)
}

struct Inputs<'a> {
    queue: &'a Receiver<Input>,
    sender: &'a Sender<Input>,
    batch: Vec<Value>,
    copy: Option<Sender<String>>,
    paste: Option<PasteText>,
    sent: u64,
}

impl<'a> Inputs<'a> {
    fn new(queue: &'a Receiver<Input>, sender: &'a Sender<Input>) -> Self {
        Self {
            queue,
            sender,
            batch: Vec::new(),
            copy: None,
            paste: None,
            sent: 0,
        }
    }

    fn stage(&mut self, event: Input) {
        match event {
            Input::Event(event) => self.batch.push(event),
            Input::Copy(reply) => {
                self.copy = Some(reply);
                self.batch.push(json!({"kind":"command", "name":"copy"}));
            }
            Input::Paste(read) => self.paste = Some(read),
        }
    }

    async fn fill(&mut self) {
        if self.batch.len() == MAX_INPUT {
            self.sender.closed().await;
            return;
        }
        // Keep input in order while the local clipboard owner responds, without blocking frames.
        if let Some(read) = &mut self.paste {
            let text = future::or(read.as_mut(), async {
                self.sender.closed().await;
                None
            }).await;
            self.paste = None;
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                self.batch.push(json!({"kind":"command", "name":"paste", "text":text}));
            }
            return;
        }
        if let Ok(event) = self.queue.recv().await {
            self.stage(event);
            while self.paste.is_none() && self.batch.len() < MAX_INPUT {
                let Ok(event) = self.queue.try_recv() else {
                    break;
                };
                self.stage(event);
            }
        }
    }

    async fn until<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = pin!(work);
        while !self.queue.is_closed() {
            let result = future::or(async { Some(work.as_mut().await) }, async {
                self.fill().await;
                None
            })
            .await;
            if result.is_some() {
                return result;
            }
        }
        None
    }

    fn assign_sequences(&mut self) -> Result<()> {
        for value in &mut self.batch {
            let event = value
                .as_object_mut()
                .ok_or(invalid("surface input is not an object"))?;
            self.sent += 1;
            if self.sent > MAX_INTEGER {
                return Err(invalid("surface input sequence exhausted"));
            }
            event.insert("seq".into(), self.sent.into());
        }
        Ok(())
    }
}

struct Wire<S> {
    stream: BufReader<S>,
    line: Vec<u8>,
    next_id: u64,
    reads: u8,
    writing: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Wire<S> {
    fn new(stream: S) -> Self {
        Self {
            stream: BufReader::new(stream),
            line: Vec::new(),
            next_id: 0,
            reads: 0,
            writing: false,
        }
    }

    async fn read(&mut self) -> Result<()> {
        if self.reads == 64 {
            self.reads = 0;
            future::yield_now().await;
        }
        // A different ready source can interrupt the read between NDJSON fragments.
        if self.line.ends_with(b"\n") {
            self.line.clear();
        }
        let remaining = READ_LIMIT - self.line.len() as u64;
        (&mut self.stream)
            .take(remaining)
            .read_until(b'\n', &mut self.line)
            .await
            .map_err(io_error("read browser stream"))?;
        if self.line.is_empty() {
            return Err(io_error("read browser stream")(io::ErrorKind::UnexpectedEof.into()));
        }
        self.reads += 1;
        check_line(&self.line)
    }

    async fn write(
        &mut self,
        method: &'static str,
        params: impl Serialize,
        timeout: Duration,
    ) -> Result<Call> {
        #[derive(Serialize)]
        struct Request<'a, P> {
            id: &'a str,
            method: &'a str,
            params: P,
        }
        self.next_id += 1;
        let id = format!("easl-browser-{}", self.next_id);
        let deadline = Instant::now() + timeout;
        let mut line = serde_json::to_vec(&Request { id: &id, method, params })
            .map_err(TransportError::Json)?;
        line.push(b'\n');
        self.writing = true;
        before_deadline(deadline, method, async {
            self.stream.get_mut().write_all(&line).await.map_err(io_error(method))
        }).await?;
        self.writing = false;
        Ok(Call { id, method, deadline })
    }

    async fn open(
        &mut self,
        board: &str,
        tile: &str,
        scale: f64,
        subscribe_timeout: Duration,
    ) -> Result<(String, Option<Vec<u8>>)> {
        let subscribe = self.write(
            "events.subscribe",
            json!({"board": board, "events": ["surface.frame", "surface.notice"]}),
            subscribe_timeout,
        ).await?;
        self.reply(&subscribe).await?;
        let open = self.write(
            "surface.stream",
            json!({"id": tile, "scale": scale, "format": "h264"}),
            OPEN_TIMEOUT,
        ).await?;
        before_deadline(open.deadline, open.method, async {
            #[derive(Deserialize)]
            struct Opened { stream: String }
            let mut early = None;
            loop {
                self.read().await?;
                match Message::read(&self.line, board)? {
                    Message::Reply(reply) => {
                        let Opened { stream } = object(reply.rpc_result(&open.id)?)?;
                        if !stream.strip_prefix("str_").is_some_and(|id| {
                            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
                        }) {
                            return Err(invalid("invalid browser stream id"));
                        }
                        return Ok((stream, early));
                    }
                    Message::Frame(_) | Message::Closed(_) if early.is_none() => {
                        early = Some(std::mem::take(&mut self.line));
                    }
                    Message::Frame(_) | Message::Closed(_) => {
                        return Err(invalid("too many events before the browser stream opened"));
                    }
                    Message::Ignore => {}
                }
            }
        }).await
    }

    async fn reply(&mut self, call: &Call) -> Result<()> {
        before_deadline(call.deadline, call.method, async {
            self.read().await?;
            let reply: Reply<'_> = parse_object(&self.line).map_err(TransportError::Json)?;
            reply.rpc_result(&call.id)?;
            Ok(())
        }).await
    }

    async fn stop(&mut self, stream: &str) -> Result<()> {
        // A failed write can leave part of a line on the socket. Disconnect instead of appending
        // a stop request to it; easld stops streams owned by the disconnected receiver.
        if self.writing {
            return Ok(());
        }
        let stop = self.write("surface.stop", json!({"stream": stream}), STOP_TIMEOUT).await?;
        before_deadline(stop.deadline, stop.method, async {
            loop {
                self.read().await?;
                if let Ok(reply) = parse_object::<Reply<'_>>(&self.line)
                    && reply.id.0 == stop.id
                {
                    return match reply.rpc_result(&stop.id) {
                        Err(TransportError::Server { code, .. }) if code == "not_found" => Ok(()),
                        result => result.map(|_| ()),
                    };
                }
            }
        }).await
    }
}

struct Call {
    id: String,
    method: &'static str,
    deadline: Instant,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    id: Option<WireString<'a>>,
    ok: Option<bool>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
    #[serde(borrow)]
    event: Option<WireString<'a>>,
    #[serde(borrow)]
    board: Option<WireString<'a>>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

enum Message<'a> {
    Reply(Reply<'a>),
    Frame(Frame<'a>),
    Closed(Notice<'a>),
    Ignore,
}

impl<'a> Message<'a> {
    fn read(line: &'a [u8], board: &str) -> Result<Self> {
        let envelope: Envelope<'_> = parse_object(line).map_err(TransportError::Json)?;
        let Some(event) = envelope.event else {
            return Ok(Self::Reply(Reply {
                id: envelope.id.ok_or(invalid("surface reply has no id"))?,
                ok: envelope.ok.ok_or(invalid("surface reply has no status"))?,
                result: envelope.result,
                error: envelope.error,
            }));
        };
        if envelope.id.is_some()
            || envelope.ok.is_some()
            || envelope.result.is_some()
            || envelope.error.is_some()
        {
            return Err(invalid("mixed surface event and reply"));
        }
        let event = event.0.as_ref();
        if !matches!(event, "surface.frame" | "surface.notice") {
            return Ok(Self::Ignore);
        }
        let event_board = envelope.board.ok_or(invalid("missing surface event board"))?;
        if event_board.0 != board {
            return Ok(Self::Ignore);
        }
        let data = || envelope.data.ok_or(invalid("missing surface event data"));
        match event {
            "surface.frame" => Ok(Self::Frame(object(data()?)?)),
            "surface.notice" => {
                let notice: Notice<'_> = object(data()?)?;
                Ok(if notice.kind.0 == "closed" {
                    Self::Closed(notice)
                } else {
                    Self::Ignore
                })
            }
            _ => unreachable!(),
        }
    }
}

fn object<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Result<T> {
    parse_object(raw.get().as_bytes()).map_err(TransportError::Json)
}

fn invalid(reason: &'static str) -> TransportError {
    TransportError::InvalidReply(reason)
}

#[derive(Deserialize)]
struct Notice<'a> {
    #[serde(borrow)]
    stream: WireString<'a>,
    #[serde(borrow)]
    kind: WireString<'a>,
    #[serde(borrow)]
    reason: Option<WireString<'a>>,
}

#[derive(Deserialize)]
struct Size<T> { w: T, h: T }

#[derive(Deserialize)]
struct Frame<'a> {
    #[serde(borrow)]
    stream: WireString<'a>,
    #[serde(borrow)]
    data: WireString<'a>,
    seq: u64,
    input: u64,
    size: Size<f64>,
    scale: f64,
    width: u32,
    height: u32,
    format: Format,
    back: bool,
    forward: bool,
    loading: bool,
    #[serde(default)]
    refresh: bool,
    supersedes: Option<u64>,
    canvas: Option<Size<u32>>,
    offset: Option<usize>,
    total: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
struct FrameInfo {
    seq: u64,
    input: u64,
    size: [f64; 2],
    scale: f64,
    raster: [u32; 2],
    format: Format,
    navigation: [bool; 3],
    refresh: bool,
    supersedes: Option<u64>,
    canvas: Option<[u32; 2]>,
}

impl Frame<'_> {
    fn info(&self) -> Result<FrameInfo> {
        fn pixels([w, h]: [u32; 2]) -> bool {
            (1..=MAX_EDGE).contains(&w) && (1..=MAX_EDGE).contains(&h) && w <= MAX_PIXELS / h
        }
        let raster = [self.width, self.height];
        let canvas = self.canvas.as_ref().map(|size| [size.w, size.h]);
        let size = [self.size.w, self.size.h];
        if !(1..=MAX_INTEGER).contains(&self.seq)
            || self.input > MAX_INTEGER
            || !size.into_iter().all(|side| side.is_finite() && side > 0.0)
            || !(self.scale > 0.0 && self.scale <= 2.0)
            || !pixels(raster)
            || canvas.is_some_and(|size| !pixels(size))
            || self.supersedes.is_some_and(|seq| !(1..self.seq).contains(&seq))
        {
            return Err(invalid("invalid surface frame metadata"));
        }
        if self.refresh
            && raster != canvas.unwrap_or(raster).map(|side| side.next_multiple_of(2).max(16))
        {
            return Err(invalid("surface refresh raster does not match its canvas"));
        }
        Ok(FrameInfo {
            seq: self.seq,
            input: self.input,
            size,
            scale: self.scale,
            raster,
            format: self.format,
            navigation: [self.back, self.forward, self.loading],
            refresh: self.refresh,
            supersedes: self.supersedes,
            canvas,
        })
    }
}

struct Assembly {
    info: FrameInfo,
    total: usize,
    bytes: Vec<u8>,
}

impl Assembly {
    fn append(&mut self, frame: &Frame<'_>, info: FrameInfo, offset: usize, total: usize) -> Result<bool> {
        if self.info != info || self.total != total || self.bytes.len() != offset {
            return Err(invalid("surface refresh chunks are inconsistent or out of order"));
        }
        let length = CHUNK.min(total - offset);
        check_base64(&frame.data.0, length)?;
        STANDARD.decode_vec(frame.data.0.as_bytes(), &mut self.bytes)
            .map_err(|_| invalid("invalid surface frame base64"))?;
        if self.bytes.len() != offset + length {
            return Err(invalid("incorrect surface refresh chunk size"));
        }
        Ok(self.bytes.len() == total)
    }
}

fn check_base64(encoded: &str, max_bytes: usize) -> Result<()> {
    if encoded.is_empty() || encoded.len() > max_bytes.div_ceil(3) * 4 {
        return Err(invalid("surface frame payload exceeds its byte limit or is empty"));
    }
    Ok(())
}

#[derive(Default)]
enum Credit<'a> {
    #[default]
    Granted,
    Refresh(Assembly),
    Presenting {
        info: FrameInfo,
        delivery: Option<Pin<Box<Send<'a, Picture>>>>,
        painted: Receiver<bool>,
    },
    Abandoned(u64),
}

impl<'a> Credit<'a> {
    fn current(&self) -> Option<(u64, bool)> {
        match self {
            Self::Granted => None,
            Self::Refresh(assembly) => Some((assembly.info.seq, true)),
            Self::Presenting { info, .. } => Some((info.seq, info.refresh)),
            Self::Abandoned(seq) => Some((*seq, true)),
        }
    }

    fn present(info: FrameInfo, image: Arc<RenderImage>, pictures: &'a Sender<Picture>) -> Self {
        let (receipt, painted) = bounded(1);
        let picture = Picture { image, size: info.size, painted: receipt };
        let delivery = match pictures.try_send(picture) {
            Ok(()) | Err(TrySendError::Closed(_)) => None,
            Err(TrySendError::Full(picture)) => Some(Box::pin(pictures.send(picture))),
        };
        Self::Presenting { info, delivery, painted }
    }

    async fn paint_receipt(&mut self) -> Option<FrameInfo> {
        let Self::Presenting { info, delivery, painted } = self else {
            return pending().await;
        };
        if let Some(send) = delivery {
            if send.await.is_err() {
                return None;
            }
            *delivery = None;
        }
        painted.recv().await.ok().filter(|&ok| ok).map(|_| *info)
    }
}

#[derive(Default)]
struct Session<'a> {
    decoder: Decoder,
    credit: Credit<'a>,
    acknowledged: u64,
    // An ACK sent just after input may be stale. Only a refresh can be superseded in that race.
    may_supersede_from: u64,
    calls: Vec<Call>,
    input_sent: Option<(usize, Option<Sender<String>>)>,
}

enum Wake {
    Wire,
    Input,
    Painted(Option<FrameInfo>),
}

impl<'a> Session<'a> {
    async fn run(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        board: &str,
        stream: &str,
        early: Option<Vec<u8>>,
        input: &mut Inputs<'_>,
        pictures: &'a Sender<Picture>,
    ) -> Result<()> {
        if input.queue.is_closed() {
            return Ok(());
        }
        self.may_supersede_from = 1;
        self.ack(wire, stream, 0).await?;
        if let Some(line) = early {
            self.message(Message::read(&line, board)?, wire, stream, pictures).await?;
        }
        loop {
            if input.queue.is_closed() || pictures.is_closed() {
                return Ok(());
            }
            let read_or_paint = future::or(
                async { wire.read().await.map(|()| Wake::Wire) },
                async { Ok(Wake::Painted(self.credit.paint_receipt().await)) },
            );
            let input_pending = self.input_sent.is_some();
            let wake = future::or(
                read_or_paint,
                async {
                    if input_pending || input.batch.is_empty() {
                        input.fill().await;
                    }
                    Ok(Wake::Input)
                },
            );
            let event = if let Some(call) = self.calls.first() {
                before_deadline(call.deadline, call.method, wake).await
            } else {
                wake.await
            };
            if input.queue.is_closed() {
                return Ok(());
            }
            match event? {
                Wake::Wire => {
                    // Parsing borrows the read buffer; reuse it after handling the message.
                    let line = std::mem::take(&mut wire.line);
                    let result = self
                        .message(Message::read(&line, board)?, wire, stream, pictures)
                        .await;
                    wire.line = line;
                    result?;
                }
                Wake::Input if self.input_sent.is_none() && !input.batch.is_empty() => {
                    self.send_input(wire, stream, input).await?;
                }
                Wake::Input => {}
                Wake::Painted(None) => return Ok(()),
                Wake::Painted(Some(frame)) => {
                    self.ack(wire, stream, frame.seq).await?;
                    self.credit = Credit::Granted;
                    self.acknowledged = frame.seq;
                    self.may_supersede_from = if frame.refresh {
                        frame.supersedes.unwrap_or(frame.seq)
                    } else {
                        frame.seq + 1
                    };
                }
            }
        }
    }

    async fn request(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        method: &'static str,
        params: impl Serialize,
    ) -> Result<()> {
        if self.calls.len() == MAX_PENDING {
            return Err(invalid("too many unanswered surface requests"));
        }
        self.calls.push(wire.write(method, params, CALL_TIMEOUT).await?);
        Ok(())
    }

    async fn ack(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        frame: u64,
    ) -> Result<()> {
        self.request(wire, "surface.ack", json!({"stream": stream, "frame": frame})).await
    }

    async fn send_input(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        input: &mut Inputs<'_>,
    ) -> Result<()> {
        #[derive(Serialize)]
        struct Batch<'a> { stream: &'a str, events: &'a [Value] }
        input.assign_sequences()?;
        if input.queue.is_closed() {
            return Ok(());
        }
        // The host cancels an outstanding refresh on fresh input. Ignore its late paint receipt
        // and any residual chunks; the replacement must declare the canceled sequence range.
        if let Some((seq, true)) = self.credit.current() {
            self.credit = Credit::Abandoned(seq);
        }
        self.request(wire, "surface.input", Batch { stream, events: &input.batch }).await?;
        self.input_sent = Some((input.batch.len(), input.copy.take()));
        input.batch.clear();
        Ok(())
    }

    async fn message(
        &mut self,
        message: Message<'_>,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        pictures: &'a Sender<Picture>,
    ) -> Result<()> {
        match message {
            Message::Reply(reply) => {
                let index = self.calls.iter().position(|call| reply.id.0 == call.id)
                    .ok_or(invalid("unexpected surface reply id"))?;
                let call = self.calls.remove(index);
                let result = reply.rpc_result(&call.id)?;
                if call.method == "surface.input" {
                    #[derive(Deserialize)]
                    struct Accepted { accepted: usize, text: Option<String> }
                    let Accepted { accepted, text } = object(result)?;
                    let Some((sent, copied)) = self.input_sent.take() else {
                        return Err(invalid("unexpected surface input reply"));
                    };
                    if sent != accepted {
                        return Err(invalid("surface input batch was not accepted"));
                    }
                    if let (Some(reply), Some(text)) = (copied, text) {
                        let _ = reply.try_send(text);
                    }
                }
                Ok(())
            }
            Message::Closed(notice) if notice.stream.0 == stream => Err(TransportError::Server {
                code: "unavailable".into(),
                message: notice.reason.map_or_else(|| "browser stream closed".into(), |reason| reason.0.into_owned()),
            }),
            Message::Frame(frame) if frame.stream.0 == stream => self.frame(frame, wire, stream, pictures).await,
            _ => Ok(()),
        }
    }

    async fn frame(
        &mut self,
        frame: Frame<'_>,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        pictures: &'a Sender<Picture>,
    ) -> Result<()> {
        let info = frame.info()?;
        let current = self.credit.current();
        if matches!(self.credit, Credit::Abandoned(seq) if seq == info.seq) && info.refresh {
            return Ok(());
        }
        let continuing = matches!(&self.credit, Credit::Refresh(assembly) if assembly.info.seq == info.seq);
        if !continuing {
            let next = self.acknowledged + 1;
            if info.seq < next
                || info.supersedes.is_some_and(|first| first < self.may_supersede_from || first > next)
                || (info.seq > next && info.supersedes.is_none())
                || current.is_some_and(|(seq, refresh)| !refresh || seq >= info.seq || info.supersedes.is_none())
            {
                return Err(invalid("surface frame exceeds credit or has an undeclared sequence gap"));
            }
            self.credit = Credit::Granted;
        }
        let bytes = match (info.refresh, frame.offset, frame.total) {
            (true, Some(offset), Some(total)) if info.format == Format::H264
                && total <= MAX_REFRESH && offset < total && offset.is_multiple_of(CHUNK) =>
            {
                if !continuing {
                    if offset != 0 {
                        return Err(invalid("surface refresh did not start at offset zero"));
                    }
                    self.credit = Credit::Refresh(Assembly {
                        info,
                        total,
                        bytes: Vec::with_capacity(total + 2),
                    });
                }
                let Credit::Refresh(assembly) = &mut self.credit else { unreachable!() };
                let complete = assembly.append(&frame, info, offset, total)?;
                self.request(wire, "surface.progress", json!({"stream": stream, "frame": info.seq, "offset": offset})).await?;
                if !complete {
                    return Ok(());
                }
                let Credit::Refresh(assembly) = std::mem::take(&mut self.credit) else { unreachable!() };
                assembly.bytes
            }
            (false, None, None) if !continuing => {
                let limit = if info.format == Format::H264 { MAX_MOTION } else { MAX_IMAGE };
                check_base64(&frame.data.0, limit)?;
                let bytes = STANDARD.decode(frame.data.0.as_bytes())
                    .map_err(|_| invalid("invalid surface frame base64"))?;
                if bytes.is_empty() || bytes.len() > limit {
                    return Err(invalid("surface frame payload exceeds its byte limit or is empty"));
                }
                bytes
            }
            _ => return Err(invalid("invalid surface refresh transport")),
        };
        let image = self.decoder.decode(info.format, &bytes, info.raster, info.canvas, info.supersedes.is_some())?;
        self.credit = Credit::present(info, image, pictures);
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[path = "browser_surface_tests.rs"]
mod tests;
