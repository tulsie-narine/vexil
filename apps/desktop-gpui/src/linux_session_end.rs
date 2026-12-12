//! Logout, shutdown and `kill`. On Linux the request to end arrives as
//! SIGTERM, or as logind's `PrepareForShutdown`; both take the app's quit
//! path, which writes any pending editor saves first.

use std::time::Duration;

use ashpd::zbus;
use futures_util::StreamExt;
use gpui::App;

use crate::menus;

/// How long a SIGTERM waits for the app to take it. A hung app ends the way
/// it did before Cap handled the signal.
const UNANSWERED_TERMINATE: Duration = Duration::from_secs(3);
/// How long a session end waits for a stop to finish before Cap quits anyway.
pub(crate) const SESSION_END_STOP_TIMEOUT: Duration = Duration::from_secs(45);

enum Ending {
    Terminate(tokio::sync::oneshot::Sender<()>),
    Shutdown,
}

pub fn install(cx: &mut App) {
    let (endings, received) = flume::unbounded();
    let terminate = endings.clone();
    gpui_tokio::Tokio::spawn(cx, async move {
        if let Err(error) = forward_terminate(terminate).await {
            tracing::warn!(%error, "SIGTERM is not handled");
        }
    })
    .detach();
    gpui_tokio::Tokio::spawn(cx, async move {
        if let Err(error) = watch_logind(endings).await {
            tracing::info!(%error, "no shutdown notifications from logind");
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        while let Ok(ending) = received.recv_async().await {
            cx.update(|cx| match ending {
                Ending::Terminate(taken) => {
                    taken.send(()).ok();
                    tracing::info!("SIGTERM received");
                    menus::quit(menus::QuitSource::SessionEnd, cx);
                }
                Ending::Shutdown => {
                    tracing::info!("system shutting down");
                    menus::quit(menus::QuitSource::SessionEnd, cx);
                }
            });
        }
    })
    .detach();
}

async fn forward_terminate(endings: flume::Sender<Ending>) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    while terminate.recv().await.is_some() {
        let (taken, answer) = tokio::sync::oneshot::channel();
        let unanswered = endings.send(Ending::Terminate(taken)).is_err()
            || tokio::time::timeout(UNANSWERED_TERMINATE, answer)
                .await
                .is_err();
        if unanswered {
            tracing::warn!("the app did not take SIGTERM; ending it");
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::raise(libc::SIGTERM);
            }
        }
    }
    Ok(())
}

async fn watch_logind(endings: flume::Sender<Ending>) -> zbus::Result<()> {
    let connection = zbus::Connection::system().await?;
    let manager = zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let mut signals = manager.receive_signal("PrepareForShutdown").await?;
    while let Some(signal) = signals.next().await {
        if matches!(signal.body().deserialize::<bool>(), Ok(true))
            && endings.send(Ending::Shutdown).is_err()
        {
            break;
        }
    }
    Ok(())
}
