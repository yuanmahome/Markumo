mod commands;
mod conversion;
mod display;
mod tool_windows;
mod detach;
mod files;
mod history;
mod lan;
mod profile_migration;
mod recovery;
mod session;
mod examples;
mod workspace;
#[cfg(feature = "segmented-prototype")]
pub mod text_document;

use commands::files::FileStore;
use commands::workspace::WorkspaceStore;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::{Emitter, Manager};
use workspace::SearchManager;

/// Registers a window's workspace service and launch record.
fn register_window(app: &tauri::AppHandle, label: &str, paths: Vec<PathBuf>) -> Result<(), String> {
    let updates = app.state::<commands::update::UpdateStore>();
    let coordinator = updates.lock().map_err(|e| e.to_string())?;
    if coordinator.owner.is_some() {
        return Err("正在安装更新，请重启后再打开新窗口。".into());
    }
    let temporary = !paths.is_empty();
    let mut ws = workspace::WorkspaceService::default();
    ws.watch_changes(app.clone(), label);
    ws.configure(
        app.path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("workspaces.json"),
    );
    if temporary {
        ws.disable_persistence()
    }
    app.state::<WorkspaceStore>().insert(label, ws)?;
    let state = app.state::<session::LaunchStore>();
    let mut registry = state.lock().map_err(|_| "启动状态不可用".to_string())?;
    if !registry.windows.contains_key(label) {
        registry.insert(label.into(), paths);
    }
    app.state::<conversion::ConversionStore>().register(label);
    Ok(())
}

/// Registers a window created by detaching a tab.
///
/// It owns no session and keeps no workspace persistence of its own, so the new
/// window cannot overwrite the main session or duplicate the workspace index.
pub(crate) fn register_detached_window(
    app: &tauri::AppHandle,
    label: &str,
) -> Result<(), String> {
    let updates = app.state::<commands::update::UpdateStore>();
    let coordinator = updates.lock().map_err(|e| e.to_string())?;
    if coordinator.owner.is_some() {
        return Err("正在安装更新，请重启后再移动标签。".into());
    }
    drop(coordinator);
    let mut ws = workspace::WorkspaceService::default();
    ws.watch_changes(app.clone(), label);
    ws.configure(
        app.path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("workspaces.json"),
    );
    ws.disable_persistence();
    app.state::<WorkspaceStore>().insert(label, ws)?;
    app.state::<session::LaunchStore>()
        .lock()
        .map_err(|_| "启动状态不可用".to_string())?
        .insert_detached(label.into());
    app.state::<conversion::ConversionStore>().register(label);
    Ok(())
}

fn cleanup_window(app: &tauri::AppHandle, label: &str) {    app.state::<conversion::ConversionStore>().close(label);
    if let Ok(mut registry) = app.state::<session::LaunchStore>().lock() {
        registry.remove(label);
    }
    app.state::<WorkspaceStore>().remove(label);
}

/// Brings a window to the front and asks its frontend to open whatever was
/// queued for it. The queued paths stay in the registry until the frontend
/// drains them, so a request that arrives before the page is ready is not lost.
fn deliver(app: &tauri::AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let _ = window.unminimize();
    let _ = window.set_focus();
    let _ = window.emit("files-pending", ());
}

/// Asks a window to select tabs it already has, without reading the files again
/// or creating duplicate tabs.
fn activate(app: &tauri::AppHandle, label: &str, paths: &[PathBuf]) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let _ = window.unminimize();
    let _ = window.set_focus();
    let _ = window.emit("external-activate", paths.to_vec());
}

/// The single-instance callback cannot build a WebView2 window synchronously.
fn route_launch(app: tauri::AppHandle, paths: Vec<PathBuf>) {
    std::thread::spawn(move || {
        if paths.is_empty() {
            let label = app.state::<session::LaunchStore>().lock().ok().and_then(|registry| {
                registry.latest_regular_window().or_else(|| registry.owner()).or_else(|| registry.latest_window())
            });
            if let Some(label) = label {
                deliver(&app, &label);
            }
        } else if let Err(error) = route_open_files(&app, paths, None) {
            eprintln!("打开文件失败：{error}");
        }
    });
}

/// Route native opens without transferring grants or loading a second copy of a document.
fn route_open_files(
    app: &tauri::AppHandle,
    paths: Vec<PathBuf>,
    encoding: Option<&str>,
) -> Result<(), String> {
    let requested = session::normalize_external_paths(paths);
    if requested.is_empty() {
        return Err("没有可打开的文件".into());
    }
    // Resolve identities before locking the file service. Release that lock
    // before taking the launch registry lock so file opens cannot deadlock.
    let identities: Vec<_> = requested.iter().map(|path| files::file_identity(path)).collect();
    let owners: Vec<_> = {
        let store = app.state::<FileStore>();
        let files = store.lock().map_err(|error| error.to_string())?;
        requested.iter().zip(identities).map(|(path, identity)| files.owner_of_path(path, identity)).collect()
    };
    let plan = {
        let state = app.state::<session::LaunchStore>();
        let mut registry = state.lock().map_err(|error| error.to_string())?;
        session::plan_external_open(&mut registry, &requested, &owners, encoding, &|label| {
            app.get_webview_window(label).is_some()
        })
    };
    for label in &plan.deliveries {
        deliver(app, label);
    }
    for (label, paths) in &plan.activate {
        activate(app, label, paths);
    }
    if let Some((label, initial)) = plan.created {
        let created = (|| {
            register_window(app, &label, initial)?;
            let mut config = app.config().app.windows[0].clone();
            config.label.clone_from(&label);
            tauri::WebviewWindowBuilder::from_config(app, &config)
                .and_then(|builder| builder.build())
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(())
        })();
        if let Err(error) = created {
            cleanup_window(app, &label);
            return Err(error);
        }
    }
    if plan.rejected {
        return Err("窗口数量已达上限，请先关闭一个窗口".into());
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let workspace_store = WorkspaceStore::default();
    let search_manager = SearchManager::default();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            route_launch(app.clone(), session::argument_paths(args, std::path::Path::new(&cwd)));
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(Arc::new(Mutex::new(files::FileService::default())))
        .manage(workspace_store)
        .manage(examples::ExampleStore::default())
        .manage(session::LaunchStore::default())
        .manage(session::SessionStore::default())
        .manage(commands::update::UpdateStore::default())
        .manage(conversion::ConversionStore::default())
        .manage(recovery::RecoveryStore::default())
        .manage(search_manager)
        .manage(tool_windows::ToolWindows::default())
        .manage(commands::detach::DetachStore::default())
        .manage(commands::tab_drag::NativeDragStore::default())
        .manage(std::sync::Arc::new(std::sync::Mutex::new(history::HistoryStore::default())))
        .setup(move |app| {
            let store = app.state::<FileStore>();
            let mut service = store.lock().map_err(|_| std::io::Error::other("文件服务状态损坏"))?;
            let app_data = app.path().app_data_dir()?;
            profile_migration::migrate(&app_data)?;
            lan::configure(app.handle(), &app_data);
            let example_service = examples::ExampleService::configure(&app_data, app.path().resource_dir()?.join("examples"), app.path().document_dir().unwrap_or_else(|_| app_data.clone()))?;
            *app.state::<examples::ExampleStore>().0.lock().map_err(|_| std::io::Error::other("示例状态损坏"))? = Some(example_service);
            service.configure(app_data.join("files.json"));
            // Initialization failure is reported by watch_external, not hidden.
            service.external_watcher = files::external::ExternalWatcher::new(app.handle().clone()).ok();
            drop(service);
            app.state::<recovery::RecoveryStore>()
                .lock()
                .map_err(|_| std::io::Error::other("恢复存储状态损坏"))?
                .configure(app_data.join("recovery"));
            // Saved-version history lives in its own directory so it can never be
            // confused with crash-recovery drafts.
            app.state::<std::sync::Arc<std::sync::Mutex<history::HistoryStore>>>()
                .lock()
                .map_err(|_| std::io::Error::other("历史版本存储状态损坏"))?
                .configure(app_data.join("history"));
            app.state::<session::SessionStore>().lock().map_err(|_|std::io::Error::other("会话状态损坏"))?.configure(app_data.join("last-session.json"));
            let paths=session::argument_paths(std::env::args(),&std::env::current_dir()?);
            let restoring_update=commands::update::restore_after_update(&app_data.join("pending-update.json"),env!("CARGO_PKG_VERSION"));
            register_window(app.handle(),"main",if restoring_update{Vec::new()}else{paths.clone()}).map_err(std::io::Error::other)?;
            if restoring_update {
                if let Some(main)=app.state::<session::LaunchStore>().lock().map_err(|_|std::io::Error::other("会话状态损坏"))?.windows.get_mut("main"){main.pending=paths.into_iter().map(|path| session::PendingFile { path, encoding: None }).collect();}
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if tool_windows::auxiliary_event(window,event) { return; }
            // Require the registered frontend close handshake. Even startup or
            // failed JS registration must not silently close an unsaved editor.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event { api.prevent_close(); }
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, position }) = event {
                // Frontend hit-tests the editor before deciding import vs open.
                // Send capabilities, never accept arbitrary frontend paths.
                if let Ok(mut files)=window.app_handle().state::<FileStore>().lock(){
                    files.set_owner(window.label());
                    let inputs=files.image_inputs(paths.clone());
                    let scale=window.scale_factor().unwrap_or(1.0);
                    let _=window.emit_to(window.label(),"native-file-drop",serde_json::json!({"inputs":inputs,"x":position.x/scale,"y":position.y/scale}));
                }
            }
            if let tauri::WindowEvent::Destroyed=event{
                let app=window.app_handle();
                commands::tab_drag::cancel_owner(&app.state::<commands::tab_drag::NativeDragStore>(),window.label(),None);
                let search=app.state::<SearchManager>();search.forget_owner(window.label());
                let previews=search.previews.clone();let owner=window.label().to_owned();
                tauri::async_runtime::spawn_blocking(move||{if let Ok(mut cache)=previews.lock(){cache.clear(&owner)}});
                app.state::<conversion::ConversionStore>().close(window.label());
                if let Ok(mut update)=app.state::<commands::update::UpdateStore>().lock(){update.release(window.label());update.statuses.remove(window.label());}
                app.state::<WorkspaceStore>().remove(window.label());
                let remaining_windows=if let Ok(mut registry)=app.state::<session::LaunchStore>().lock(){
                    registry.remove(window.label());
                    registry.order.clone()
                }else{Vec::new()};
                for label in remaining_windows {
                    let _=app.emit_to(label,"search-peer-message",serde_json::json!({"source":window.label(),"payload":{"kind":"changed"}}));
                }
                // A detached window that closed before adopting must not leak
                // the document body or keep the source tab blocked.
                commands::detach::forget_window(
                    app,
                    &app.state::<commands::detach::DetachStore>().inner().clone(),
                    &app.state::<FileStore>().inner().clone(),
                    window.label(),
                );
                if let Ok(mut files)=app.state::<FileStore>().lock(){files.release_owner(window.label());}
            }
        })
        .invoke_handler(tauri::generate_handler![
            lan::lan_status, lan::lan_action,
            tool_windows::search_window_open,tool_windows::search_window_identity,
            tool_windows::search_window_send,tool_windows::search_window_dock,
            tool_windows::search_peer_windows,tool_windows::search_peer_send,tool_windows::search_peer_buffers,
            tool_windows::mini_window,tool_windows::mini_pin,
            commands::update::update_runtime, commands::update::report_update_window, commands::update::update_windows_status,
            commands::update::begin_update_install, commands::update::end_update_install, commands::update::mark_update_pending,
            commands::update::clear_update_pending, commands::update::confirm_update_startup,
            commands::app::get_app_version,
            commands::app::ensure_update_window,
            commands::workspace::open_example_workspace, commands::workspace::acknowledge_example_workspace, commands::session::initialize_launch,commands::session::persist_session, commands::session::publish_session_snapshot, commands::session::prepare_empty_window_close,
            commands::detach::detach_tab_to_window, commands::detach::take_detached_document,
            commands::tab_drag::begin_tab_drag,commands::tab_drag::cancel_tab_drag,
            commands::detach::detach_status,
            commands::detach::commit_detach, commands::detach::cancel_detach,
            commands::history::history_record, commands::history::history_import, commands::history::history_list,
            commands::history::history_read, commands::history::history_delete,
            commands::history::history_clear, commands::history::history_usage,
            commands::recovery::recovery_list, commands::recovery::recovery_read,
            commands::recovery::recovery_save, commands::recovery::recovery_delete,
            commands::app::open_external_link,
            commands::settings::load_editor_settings, commands::settings::save_editor_settings,
            commands::files::open_dialog, commands::files::save_dialog,
            commands::files::open_recent, commands::files::open_recent_in_regular_window, commands::files::reopen_file,
            commands::files::save_file, commands::files::release_file,
            commands::files::check_external_file, commands::files::read_external_file, commands::files::watch_external_files,
            commands::files::begin_external_watch, commands::files::end_external_watch,
            commands::files::read_class_hex,
            commands::files::media_metadata,
            commands::files::read_media_chunk,
            commands::files::open_media_default,
            commands::files::read_markdown_image, commands::files::resolve_export_link,
            commands::files::reveal_markdown_image,
            commands::files::open_markdown_image_default,
            commands::files::choose_markdown_images,commands::files::import_markdown_image,
            commands::files::authorize_markdown_image_directory,commands::files::release_image_inputs,
            commands::files::authorize_markdown_image_read,
            commands::files::open_dropped_files,commands::files::clipboard_image_files,
            commands::workspace::reveal_workspace_node,
            commands::files::drain_pending, commands::files::file_preferences, commands::files::persist_layout,
            commands::workspace::open_workspace_dialog,
            commands::workspace::open_dropped_workspace,
            commands::workspace::remove_workspace_folder,
            commands::workspace::restore_workspace_folders,
            commands::workspace::open_workspace_path,
            commands::workspace::open_workspace_file,
            commands::workspace::read_directory,
            commands::workspace::workspace_file_visible,
            commands::workspace::create_workspace_file,
            commands::workspace::create_workspace_directory,
            commands::workspace::rename_workspace_node,
            commands::workspace::delete_workspace_node,
            commands::workspace::move_workspace_node,
            commands::workspace::get_recent_workspaces,
            commands::workspace::search_workspace,
            commands::workspace::preview_workspace_search,
            commands::workspace::clear_workspace_search_preview,
            commands::workspace::choose_workspace_search_directory,
            commands::workspace::preview_workspace_replace,
            commands::workspace::apply_workspace_replace,
            commands::workspace::validate_workspace_replace,
            commands::workspace::cancel_workspace_search,
            commands::workspace::find_workspace_files,
            commands::workspace::set_workspace_ignored,
            commands::workspace::reveal_in_explorer,
            commands::conversion::export_save_dialog,
            commands::conversion::import_open_dialog,
            commands::conversion::release_conversion_lease,
            commands::conversion::read_conversion_html,
            commands::conversion::save_conversion_bytes,
            commands::conversion::prepare_docx_import,
            commands::conversion::commit_docx_import,
            commands::conversion::print_to_pdf,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Markumo")
        .run(|_app, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls, .. } = _event {
                let paths: Vec<_> = urls.into_iter().filter_map(|url| url.to_file_path().ok()).collect();
                if !paths.is_empty() {
                    route_launch(_app.clone(), paths);
                }
            }
        });
}
