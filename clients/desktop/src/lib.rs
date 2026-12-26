mod graph_model;
mod model;
mod transport;

pub use graph_model::{GraphEdge, GraphNode, GraphSource, GraphStatus, KnowledgeGraph};
pub use model::{
    Arrow, Ask, AskContext, AskOption, Asked, AttentionMarker, BODY_COLUMNS, BODY_LINES, BoardObject,
    BoardSnapshot, Body, BodyFont, Camera, DrawingColor, DrawingStyle, Ending, Fill, Frame, INK_POINTS, Kind,
    Outcome, RouteStyle, Scene, Shape, ShapeKind, Stroke, rfc3339,
};
#[cfg(feature = "viewer")]
pub use model::{AgentReport, Comparison, MermaidLine, NoteKind, PageIntent, Problem, Reroute, Shown, WebPage, folder_name, note_lines, reroute};
#[cfg(unix)]
pub use transport::{authenticate_peer, probe_local_socket};
#[cfg(feature = "viewer")]
pub use transport::{AttentionLifecycle, BrowserCommand, browser_call, browser_surface, client_link, follow_board_attention};
#[cfg(feature = "viewer")]
pub use transport::{
    CODE_WINDOW, ChangesRequest, CodePreview, CodeRequest, DiffNavigation, ImagePreview, Media, PreviewError,
    changes_preview, code_preview, expand_tabs, image_original, image_preview, media, media_file, note_preview, tile_render_preview,
    is_tile_preview, HostFile, api_call, board_scene, copy_host_file,
    FollowPlace, follow_history, reaim_follow_file,
};
#[cfg(all(target_os = "linux", feature = "viewer"))]
pub use transport::{LinuxProcessGroup, LinuxSshProbe, spawn_group_leader};
#[cfg(feature = "viewer")]
pub use transport::{CodeAnswer, CodeHost, LanguageServer, NamedSymbol, Place, Position, Question, ServerConfig, Symbol};
#[cfg(feature = "viewer")]
pub use transport::{WorkAct, WorkAction, WorkFeed, WorkItem, WorkProgress, WorkSection, WorkState, WorkUpdate, follow_work};
pub use transport::{ClipboardObject, PasteObject};
pub use transport::{
    Answer, AnswerRequests, Answered, Answers, ArrowEndpoint, BatchEdit, BoardTarget, BoardUpdate, Closing,
    CodeLocation, CodeRef, ComposerReceipt, Drawing, DrawingChange, Edit, EditAction, EditOutcome,
    Follower, Host, Link, NoteText, OpenBoard, PromptLink, QuestionStep, Relay, ReviewChange, Seen, SeenReport, TransportError,
    answer_channel, decode_reply, encode_rpc, follow_board, read_reply, spawn_prompt, write_edits,
};
