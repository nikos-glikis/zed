//! The app's badge on the dock: a count and an urgent mark, sent as the
//! `com.canonical.Unity.LauncherEntry` D-Bus signal that Ubuntu Dock, Dash to
//! Dock, KDE Plasma and Plank read. Docks drop it when the app leaves the bus.

use ashpd::zbus::{self, names::BusName, zvariant::Variant};
use futures::{StreamExt as _, channel::mpsc};
use gpui::BackgroundExecutor;
use std::collections::HashMap;

/// Sends each `(count, urgent)` given to the returned sender, for the app
/// whose desktop file is `{app_id}.desktop`.
pub(crate) fn start(
    executor: &BackgroundExecutor,
    app_id: String,
) -> mpsc::UnboundedSender<(usize, bool)> {
    let (sender, mut receiver) = mpsc::unbounded::<(usize, bool)>();
    executor
        .spawn(async move {
            let connection = match zbus::Connection::session().await {
                Ok(connection) => connection,
                Err(error) => {
                    log::debug!("no session bus for the dock badge: {error:?}");
                    return;
                }
            };
            let app_uri = format!("application://{app_id}.desktop");
            while let Some((count, urgent)) = receiver.next().await {
                if let Err(error) = send(&connection, &app_uri, count, urgent).await {
                    log::debug!("failed to update the dock badge: {error:?}");
                }
            }
        })
        .detach();
    sender
}

async fn send(
    connection: &zbus::Connection,
    app_uri: &str,
    count: usize,
    urgent: bool,
) -> zbus::Result<()> {
    let properties = HashMap::from([
        ("count", Variant::from(count as i64)),
        ("count-visible", Variant::from(count > 0)),
        ("urgent", Variant::from(urgent)),
    ]);
    connection
        .emit_signal(
            None::<BusName>,
            "/com/canonical/unity/launcherentry/app",
            "com.canonical.Unity.LauncherEntry",
            "Update",
            &(app_uri, properties),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use ashpd::zbus::zvariant::OwnedValue;
    use std::io::{BufRead as _, BufReader};
    use std::process::Stdio;
    use std::time::Duration;

    /// A dock on the bus gets the app, its count and its urgency.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "this test owns and reaps a real D-Bus daemon"
    )]
    fn a_dock_gets_the_count_and_urgency() -> anyhow::Result<()> {
        let mut daemon = gpui_util::new_std_command("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().context("no D-Bus address")?)
            .read_line(&mut address)?;
        let address = address.trim().to_owned();

        let received = async_io::block_on(futures::future::select(
            Box::pin(async {
                let dock = zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await?;
                dock.call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "AddMatch",
                    &("interface='com.canonical.Unity.LauncherEntry'",),
                )
                .await?;
                let mut messages = zbus::MessageStream::from(&dock);
                let app = zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await?;
                send(&app, "application://dev.zed.Zed.desktop", 3, true).await?;
                loop {
                    let message = messages.next().await.context("bus closed")??;
                    if message
                        .header()
                        .member()
                        .is_some_and(|member| member == "Update")
                    {
                        let body: (String, HashMap<String, OwnedValue>) =
                            message.body().deserialize()?;
                        return anyhow::Ok(body);
                    }
                }
            }),
            Box::pin(async {
                async_io::Timer::after(Duration::from_secs(15)).await;
                anyhow::bail!("no badge update within 15 seconds")
            }),
        ))
        .factor_first()
        .0;
        daemon.kill().ok();
        daemon.wait().ok();

        let (app_uri, properties) = received?;
        assert_eq!(app_uri, "application://dev.zed.Zed.desktop");
        assert_eq!(i64::try_from(&properties["count"])?, 3);
        assert!(bool::try_from(&properties["count-visible"])?);
        assert!(bool::try_from(&properties["urgent"])?);
        Ok(())
    }
}
