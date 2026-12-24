mod graph_model;
mod model;
mod transport;

pub use graph_model::{GraphEdge, GraphNode, GraphSource, GraphStatus, KnowledgeGraph};
pub use model::{
    Arrow, Ask, AskContext, AskOption, Asked, AttentionMarker, BODY_COLUMNS, BODY_LINES, BoardObject,
    BoardSnapshot, Body, BodyFont, Camera, DrawingColor, DrawingStyle, Fill, Frame, INK_POINTS, Kind,
    RouteStyle, Scene, Shape, ShapeKind, Stroke,
};
#[cfg(feature = "viewer")]
pub use model::{MermaidLine, NoteKind, Problem, note_lines};
#[cfg(unix)]
pub use transport::probe_local_socket;
#[cfg(feature = "viewer")]
pub use transport::{AttentionLifecycle, BrowserCommand, browser_call, browser_surface, follow_board_attention};
#[cfg(feature = "viewer")]
pub use transport::{
    CODE_WINDOW, ChangesRequest, CodePreview, CodeRequest, DiffNavigation, ImagePreview, PreviewError,
    changes_preview, code_preview, image_original, image_preview, media_file, note_preview, tile_render_preview,
};
#[cfg(all(target_os = "linux", feature = "viewer"))]
pub use transport::{LinuxProcessGroup, LinuxSshProbe, spawn_group_leader};
pub use transport::{ClipboardObject, PasteObject};
pub use transport::{
    Answer, AnswerRequests, Answered, Answers, ArrowEndpoint, BatchEdit, BoardTarget, BoardUpdate,
    CodeLocation, CodeRef, ComposerReceipt, Drawing, DrawingChange, Edit, EditAction, EditOutcome,
    Follower, Host, Link, NoteText, OpenBoard, PromptLink, Relay, Seen, SeenReport, TransportError,
    answer_channel, decode_reply, encode_rpc, follow_board, read_reply, spawn_prompt,
};
