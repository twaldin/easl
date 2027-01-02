mod call_graph;
mod graph_model;
mod model;
#[cfg(feature = "mods")]
pub mod mods;
mod transport;

pub use call_graph::{Aim, Direction, Graph as CallGraph, Node as CallNode, Spec as CallSpec};
#[cfg(feature = "viewer")]
pub use call_graph::{Code as CallSource, build as build_call_graph};
pub use graph_model::{
    CODE_LINE, CallTile, GraphEdge, GraphNode, GraphSource, GraphStatus, KnowledgeGraph, NAME_HEIGHT, NodeCode, Opens, PLACE_HEIGHT,
};
pub use model::{
    Arrow, Ask, AskContext, AskOption, Asked, AttentionMarker, BODY_COLUMNS, BODY_LINES, BoardObject,
    BoardSnapshot, Body, BodyFont, Camera, DrawingColor, DrawingStyle, Ending, Fill, Frame, INK_POINTS, Kind,
    Outcome, RouteStyle, Scene, Shape, ShapeKind, Stroke, rfc3339,
};
#[cfg(feature = "viewer")]
pub use model::{AgentReport, Comparison, FenceLine, MERMAID, NoteBlock, NoteKind, NoteLines, NotePlace, PageIntent, Problem, Reroute, Shown, WebPage, folder_name, note_lines, quoted_file, reroute};
#[cfg(unix)]
pub use transport::{authenticate_peer, open_local_socket, probe_local_socket};
#[cfg(feature = "viewer")]
pub use transport::{AttentionLifecycle, BrowserCommand, Drawer, PageLook, browser_call, browser_look, browser_surface, client_link, follow_board_attention, host_ports};
#[cfg(feature = "viewer")]
pub use transport::{
    CODE_WINDOW, ChangesRequest, CodePreview, CodeRequest, DiffNavigation, ImagePreview, Media, PreviewError,
    changes_preview, code_preview, expand_tabs, image_original, FileLines, NoteExcerpt, note_excerpts, image_preview, media, media_file, note_preview, tile_render_preview,
    is_tile_preview, HostFile, api_call, board_scene, copy_host_file, MAX_IMAGE_BYTES, MAX_NOTE_IMAGE_BYTES, note_bitmap, note_bitmap_size,
    FollowPlace, follow_history, reaim_follow_file,
};
#[cfg(all(target_os = "linux", feature = "viewer"))]
pub use transport::{LinuxProcessGroup, LinuxSshProbe, spawn_group_leader};
#[cfg(all(windows, feature = "viewer"))]
pub use transport::JobProcess;
#[cfg(feature = "viewer")]
pub use transport::{CodeAnswer, CodeHost, file_url, LanguageServer, NamedSymbol, Place, Position, Question, ServerConfig, Symbol, Trouble};
#[cfg(feature = "viewer")]
pub use transport::{WorkAct, WorkAction, WorkFeed, WorkItem, WorkProgress, WorkSection, WorkState, WorkUpdate, follow_work, run_host_command};
pub use transport::{ClipboardObject, PasteObject};
pub use transport::{
    Answer, AnswerRequests, Answered, Answers, ArrowEndpoint, BatchEdit, BoardTarget, BoardUpdate, Closing,
    ClosedBoard, CodeLocation, CodeRef, ComposerReceipt, Drawing, DrawingChange, Edit, EditAction, EditOutcome,
    Follower, Host, HostBoards, LatestChange, LatestReplay, Link, NoteText, OpenBoard, Opened, PromptLink, QuestionStep, Relay, ReviewChange, Seen, SeenReport, TransportError, Worktree,
    answer_channel, decode_reply, encode_rpc, follow_board, read_reply, spawn_prompt, write_edits,
};
