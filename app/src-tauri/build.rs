fn main() {
    let target = tauri_utils::platform::Target::from_triple(&std::env::var("TARGET").unwrap());
    let (mut config, _) = tauri_utils::config::parse::read_from(target, std::path::Path::new(".")).unwrap();
    if let Ok(overrides) = std::env::var("TAURI_CONFIG") {
        json_patch::merge(&mut config, &serde_json::from_str(&overrides).unwrap());
    }
    let config: tauri_utils::config::Config = serde_json::from_value(config).unwrap();
    assert!(config.app.app_directories_override.is_none(), "CLI 등록은 Tauri 기본 설정 디렉터리를 사용합니다");
    println!("cargo:rustc-env=ZXT_APP_IDENTIFIER={}", config.identifier);

    let app = tauri_build::AppManifest::new().commands(&[
        "terminal_open", "terminal_start", "terminal_input", "terminal_resize", "terminal_ack",
        "terminal_close", "terminal_ai_report", "elevation_open", "elevation_open_remote", "workspace_window",
        "connection_test_start", "connection_test_wait", "connection_test_cancel", "connection_save",
        "connection_capabilities", "connection_password_state", "connection_password_set", "connection_password_delete",
        "vault_search", "vault_import", "vault_reimport", "vault_close",
        "connection_ssh_test_attach",
        "connections_load",
        "register_saved_ssh_host", "trust_saved_ssh_host", "connection_pick_key_file",
        "connection_group_save", "connection_group_delete", "connection_target_delete", "connection_target_save",
        "tunnel_tab_open", "tunnel_start", "tunnel_status", "tunnel_share", "tunnel_tab_close",
        "tunnel_saved_list", "tunnel_saved_save", "tunnel_saved_delete", "tunnel_saved_start", "tunnel_saved_stop", "tunnel_saved_autostart",
        "rdp_prepare", "rdp_connect", "rdp_input", "rdp_input_batch", "rdp_ack", "rdp_close",
        "vnc_create", "vnc_connect", "vnc_input", "vnc_ack", "vnc_close",
        "editor_local_open", "editor_local_save", "editor_local_compare", "editor_local_reload",
        "editor_local_close",
        "editor_local_cli_pending", "editor_local_cli_claim", "editor_local_cli_respond",
        "editor_remote_nano_pending", "editor_remote_nano_claim",
        "editor_remote_nano_mounted", "editor_remote_nano_failed",
        "editor_sftp_attach", "editor_sftp_list", "editor_sftp_open", "editor_sftp_compare",
        "editor_sftp_reload", "editor_sftp_save", "editor_sftp_close", "editor_sftp_detach",
        "editor_sftp_upload", "editor_sftp_copy", "editor_sftp_drag", "editor_sftp_move", "editor_sftp_delete",
        "ai_targets", "ai_models", "ai_select", "ai_propose", "ai_decide",
        "ai_agent_send", "ai_agent_compact", "ai_agent_cancel", "ai_agent_reset", "ai_agent_decide", "ai_agent_decide_all", "ai_agent_allow", "ai_agent_screen",
        "ai_cancel_proposal",
        "ai_decisions",
        "ssm_discovery",
        "ssm_target_relogin", "ssm_target_relogin_cancel",
        "storage_open", "storage_list_buckets", "storage_list_objects", "storage_select_local_file",
        "storage_compatible_load", "storage_compatible_open",
        "storage_compatible_enroll",
        "storage_count_previous_files",
        "storage_upload", "storage_download", "storage_cancel_approval", "storage_close",
        "storage_local_open_root", "storage_local_list", "storage_local_select",
        "storage_relogin",
        "storage_edit_open", "storage_edit_compare", "storage_edit_reload", "storage_edit_save",
        "storage_edit_close",
        "ai_cli_review",
        "ai_policy", "ai_set_policy",
        "ai_exec_approve", "ai_exec_start", "ai_exec_status", "ai_exec_stop",
        "ai_session_selection", "ai_session_select", "ai_session_confirm", "ai_session_clear",
        "ai_settings_load", "ai_provider_save", "ai_provider_delete", "ai_provider_key_set", "ai_provider_models",
        "ai_model_save", "ai_model_select",
        "settings_get", "settings_update", "settings_themes",
        "ai_extensions", "ai_instructions_import", "ai_skill_import", "ai_instructions_open", "ai_skills_open",
        "transfer_export", "transfer_preview", "transfer_apply", "transfer_cancel",
        "ai_mcp_status", "ai_mcp_restart", "ai_mcp_open", "ai_mcp_import",
        "ai_conversations_list", "ai_conversation_open", "ai_conversation_delete",
    ]);
    let mut attributes = tauri_build::Attributes::new().app_manifest(app);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        attributes = attributes.windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest());
        // Common Controls v6는 Tauri 실행 파일과 라이브러리 테스트에 필요하다.
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
    tauri_build::try_build(attributes).expect("failed to build app permissions");
}
