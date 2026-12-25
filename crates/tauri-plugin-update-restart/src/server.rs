//! The app's side of the endpoint: one request per connection.
//!
//! The endpoint is made and checked as the developer CLI's (`dev_ipc::local`): this user only. A request that quits the
//! app is answered first; the client says with an empty line that it has the answer, and the connection stays open until
//! the process ends.

use std::sync::Arc;
use std::time::Duration;

use dev_ipc::{DevError, local};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::protocol::{Command, MAX_LINE_BYTES, PROTOCOL_VERSION, Reply, Request, Status};
use crate::work::{Purpose, Refusal, Works};

/// The endpoint of an app: `<runtime>/3pino-works/<app_id>/update.sock`, or the named pipe.
pub const CHANNEL: &str = "update";
/// An app with the administrator's rights is reached by the same user's Pinohub without them.
pub const OPTIONS: local::Options = local::Options {
    across_elevation: true,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the client has to say that it has the reply before the app closes anyway
const ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// The app behind the endpoint.
pub trait App: Send + Sync + 'static {
    fn works(&self) -> &Works;
    /// Linux: the executable has been replaced
    fn replaced(&self) -> bool;
    /// Blocks while it asks the windows
    fn status(&self) -> Status;
    /// Saves and interrupts, then quits or restarts. Returns at once
    fn leave(self: Arc<Self>, purpose: Purpose);
}

/// What to do once the client has the reply
type After = Box<dyn FnOnce() + Send>;

fn error(code: &str, message: &str) -> Reply {
    Reply::Error {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

async fn answer<A: App>(app: &Arc<A>, command: Command) -> (Reply, Option<After>) {
    let asked = app.clone();
    let Ok(mut status) = tokio::task::spawn_blocking(move || asked.status()).await else {
        return (error("failed", "the app cannot tell its status"), None);
    };
    let (purpose, confirmed) = match command {
        Command::Status => return (Reply::Status { status }, None),
        Command::Exit { confirmed } => (Purpose::Exit, confirmed),
        Command::Restart { confirmed } => {
            if !app.replaced() {
                return (Reply::NotReplaced { status }, None);
            }
            (Purpose::Restart, confirmed)
        }
    };
    let accepted = |mut status: Status| {
        status.closing = true;
        match purpose {
            Purpose::Restart => Reply::Restarting { status },
            _ => Reply::Exiting { status },
        }
    };
    match app.works().close(purpose, confirmed.as_deref()) {
        Ok(()) => {
            let app = app.clone();
            (accepted(status), Some(Box::new(move || app.leave(purpose))))
        }
        // Already on the way: the client waits for it too
        Err(Refusal::Closing(closing)) if closing == purpose => {
            (accepted(status), Some(Box::new(|| {})))
        }
        Err(Refusal::Confirm(snapshot)) => {
            snapshot.apply(&mut status);
            (Reply::Confirm { status }, None)
        }
        Err(Refusal::Closing(_) | Refusal::Prepared) => {
            (error("busy", "an update is in progress"), None)
        }
    }
}

async fn write<S: AsyncWrite + Unpin>(stream: &mut S, reply: &Reply) {
    let Ok(mut line) = serde_json::to_vec(reply) else {
        return;
    };
    line.push(b'\n');
    if stream.write_all(&line).await.is_ok() {
        let _ = stream.flush().await;
    }
}

/// Answers the one request of a connection. `keep` gets the connection of a request that closes the app.
async fn serve<A, S>(app: Arc<A>, mut stream: S, keep: impl FnOnce(S))
where
    A: App,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let read = local::read_line(&mut stream, MAX_LINE_BYTES);
    let Ok(Ok(Some(line))) = tokio::time::timeout(REQUEST_TIMEOUT, read).await else {
        return;
    };
    let (reply, after) = match serde_json::from_slice::<Request>(&line) {
        Ok(request) if request.v == PROTOCOL_VERSION => answer(&app, request.command).await,
        Ok(_) => (error("unsupported", "unsupported protocol version"), None),
        Err(_) => (error("invalid", "the request is not valid"), None),
    };
    write(&mut stream, &reply).await;
    match after {
        Some(after) => {
            // Closing right after writing could lose the reply
            let ack = local::read_line(&mut stream, 1);
            let _ = tokio::time::timeout(ACK_TIMEOUT, ack).await;
            keep(stream);
            after();
        }
        None => local::drain(&mut stream).await,
    }
}

/// Listens for the requests to `app` (call it inside a tokio runtime).
pub fn bind<A: App>(endpoint: local::Endpoint, app: Arc<A>) -> Result<local::Server, DevError> {
    // Kept open until the process ends, which tells the client that the app has quit
    bind_keeping(endpoint, app, std::mem::forget)
}

pub(crate) fn bind_keeping<A, K>(
    endpoint: local::Endpoint,
    app: Arc<A>,
    keep: K,
) -> Result<local::Server, DevError>
where
    A: App,
    K: Fn(local::ServerStream) + Clone + Send + Sync + 'static,
{
    local::Server::bind(endpoint, OPTIONS, move |stream, _stopped| {
        serve(app.clone(), stream, keep.clone())
    })
}
