// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::{sync::Arc, time::Duration};

use tokio::sync::Mutex;
use wsl_pilot::pilot::{
    client,
    protocol::{self, Operation, Request, Response},
    wsl::registered_disk_size,
};

use crate::ui::data::{self, CompactNotice};
use crate::{AppState, AppWindow};

async fn watch_compaction(window: &slint::Weak<AppWindow>, distro: &str) {
    let request = Request {
        version: protocol::VERSION,
        distro: distro.to_owned(),
        operation: Operation::Watch,
    };
    // The mutation starts Pilot if needed. A separate bounded watch connection
    // must not start Windows/WSL, block the operation, or poll unrelated rows.
    let pipe = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match client::open(&request).await {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
                result => return result,
            }
        }
    })
    .await;
    let Ok(Ok(mut pipe)) = pipe else {
        return;
    };

    while let Ok(response) = protocol::read::<Response>(&mut pipe).await {
        if response.version != protocol::VERSION {
            break;
        }
        let Ok((status, _)) = client::status(response) else {
            break;
        };
        data::update_compaction_progress(window, distro, status);
    }
}

pub fn setup(app: &AppWindow, app_handle: slint::Weak<AppWindow>, app_state: Arc<Mutex<AppState>>) {
    let window = app_handle.clone();
    app.on_open_compress_dialog(move |name| {
        if let Some(app) = window.upgrade() {
            app.set_compress_distro_name(name);
            app.set_show_compress_dialog(true);
        }
    });

    app.on_confirm_compress(move |name| {
        if let Some(app) = app_handle.upgrade() {
            app.set_show_compress_dialog(false);
        }
        if !data::begin_compaction(name.as_str()) {
            return;
        }

        let window = app_handle.clone();
        let state = app_state.clone();
        let name = name.to_string();
        tokio::spawn(async move {
            // Render a local pending row with no assumed percentage while the daemon accepts.
            tokio::spawn(data::refresh_distros_ui(window.clone(), state.clone()));
            let result = {
                let operation = client::request(&name, Operation::Compact);
                tokio::pin!(operation);
                tokio::select! {
                    result = &mut operation => result,
                    () = watch_compaction(&window, &name) => operation.await,
                }
                .and_then(client::status)
            };
            let notice = match result {
                Ok(_) => {
                    // Registry metadata only; never start WSL or touch another disk for size.
                    let distro = name.clone();
                    let size = tokio::task::spawn_blocking(move || registered_disk_size(&distro))
                        .await
                        .ok()
                        .and_then(Result::ok);
                    CompactNotice::Completed(size)
                }
                Err(error) => CompactNotice::Failed(error.to_string()),
            };
            data::finish_compaction(name, notice);
            data::refresh_distros_ui(window, state).await;
        });
    });
}
