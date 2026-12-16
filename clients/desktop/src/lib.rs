mod model;
mod transport;

pub use model::{
    Arrow, Ask, AskContext, AskOption, Asked, BODY_COLUMNS, BODY_LINES, BoardObject, BoardSnapshot,
    Body, BodyFont, Camera, Fill, Frame, Kind, RouteStyle, Scene, Shape, ShapeKind, Stroke,
};
pub use transport::{
    Answer, AnswerRequests, Answered, Answers, ArrowEndpoint, BatchEdit, BoardTarget, BoardUpdate,
    Drawing, Edit, EditAction, EditOutcome, Follower, Host, Link, NoteText, OpenBoard, Relay,
    TransportError, answer_channel, decode_reply, follow_board, read_reply,
};
#[cfg(unix)]
pub use transport::probe_local_socket;
