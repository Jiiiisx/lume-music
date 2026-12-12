use std::path::Path;

use iced::widget::{
    button, column, container, image, row, scrollable, space, text, text_input, toggler,
};
use iced::{Alignment, Background, Color, Element, Length};
use lume_providers::{SpotifyAccountTier, SPOTIFY_WEB_API_REDIRECT_URI};
use lume_storage::{AppConfig, AudioQuality, GlassmorphismMode, LyricsVisualMode};

use crate::theme::{AccentTheme, FONT_BOLD, FONT_MEDIUM, FONT_SEMIBOLD};
use crate::views::{CloudSyncSettingsProps, Message, SpotifySettingsProps};
use crate::widgets::{
    glass_button_style, glass_card_style, glass_input_style, glass_panel, hidden_scrollbar,
    icon_folder, icon_link, icon_plus, icon_refresh, icon_trash, primary_pill_button_style,
    thin_scrollable_style, ICON_LIGHT, ICON_MUTED, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub fn view_settings<'a>(
    config: &'a AppConfig,
    scanning: bool,
    scan_summary: Option<&'a str>,
    yt_dlp_detected: Option<&'a Path>,
    spotify: SpotifySettingsProps<'a>,
    cloud_sync: CloudSyncSettingsProps<'a>,
    accent: AccentTheme,
) -> Element<'a, Message> {

    let appearance = column![
        text("Appearance & Glassmorphism")
            .size(16)
            .font(FONT_SEMIBOLD)
            .color(TEXT_PRIMARY),
        row![
            button(text("Crystal Clear (Recommended)").size(13).font(FONT_MEDIUM))
                .padding([9, 16])
                .style(glass_button_style(
                    config.glassmorphism_mode == GlassmorphismMode::WindowsAcrylic,
                    accent,
                ))
                .on_press(Message::SetGlassmorphismMode(
                    GlassmorphismMode::WindowsAcrylic
                )),
            button(text("Ultra-Pure Glass").size(13).font(FONT_MEDIUM))
                .padding([9, 16])
                .style(glass_button_style(
                    config.glassmorphism_mode == GlassmorphismMode::PureClear,
                    accent,
                ))
                .on_press(Message::SetGlassmorphismMode(GlassmorphismMode::PureClear)),
            button(text("Album Cinema Glow").size(13).font(FONT_MEDIUM))
                .padding([9, 16])
                .style(glass_button_style(
                    config.glassmorphism_mode == GlassmorphismMode::DynamicAlbumBlur,
                    accent,
                ))
                .on_press(Message::SetGlassmorphismMode(
                    GlassmorphismMode::DynamicAlbumBlur
                )),
        ]
        .spacing(10)
        .wrap(),
        text("Lyrics Visual Mode")
            .size(15)
            .font(FONT_SEMIBOLD)
            .color(TEXT_PRIMARY),
        row![
            button(text("Spicy Smooth (Spring + Depth)").size(13).font(FONT_MEDIUM))
                .padding([9, 16])
                .style(glass_button_style(
                    config.lyrics_visual_mode == LyricsVisualMode::SpicySmooth,
                    accent,
                ))
                .on_press(Message::SetLyricsVisualMode(LyricsVisualMode::SpicySmooth)),
            button(text("Ultra-Light (Static Minimal)").size(13).font(FONT_MEDIUM))
                .padding([9, 16])
                .style(glass_button_style(
                    config.lyrics_visual_mode == LyricsVisualMode::UltraLight,
                    accent,
                ))
                .on_press(Message::SetLyricsVisualMode(LyricsVisualMode::UltraLight)),
        ]
        .spacing(10)
        .wrap(),
        toggler(config.reduced_motion)
            .label("Reduced Motion (disables shader & spring frame ticks)")
            .on_toggle(Message::SetReducedMotion)
            .text_size(13),
    ]
    .spacing(12);

    let behavior = column![
        text("Desktop & Playback Behavior")
            .size(16)
            .font(FONT_SEMIBOLD)
            .color(TEXT_PRIMARY),
        text("Streaming Audio Quality & Bandwidth")
            .size(14)
            .font(FONT_SEMIBOLD)
            .color(TEXT_PRIMARY),
        text("Completed tracks are cached locally (up to 300 MB LRU) so repeats and replays use 0 internet data.")
            .size(12)
            .color(TEXT_SECONDARY),
        row![
            button(text(AudioQuality::Low.label()).size(12).font(FONT_MEDIUM))
                .padding([8, 14])
                .style(glass_button_style(
                    config.audio_quality == AudioQuality::Low,
                    accent,
                ))
                .on_press(Message::SetAudioQuality(AudioQuality::Low)),
            button(text(AudioQuality::Standard.label()).size(12).font(FONT_MEDIUM))
                .padding([8, 14])
                .style(glass_button_style(
                    config.audio_quality == AudioQuality::Standard,
                    accent,
                ))
                .on_press(Message::SetAudioQuality(AudioQuality::Standard)),
            button(text(AudioQuality::High.label()).size(12).font(FONT_MEDIUM))
                .padding([8, 14])
                .style(glass_button_style(
                    config.audio_quality == AudioQuality::High,
                    accent,
                ))
                .on_press(Message::SetAudioQuality(AudioQuality::High)),
            button(
                row![
                    icon_trash(12.0, ICON_LIGHT),
                    text("Clear Audio Cache").size(12).font(FONT_MEDIUM),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([8, 14])
            .style(glass_button_style(false, accent))
            .on_press(Message::ClearAudioCache),
        ]
        .spacing(8)
        .wrap(),
        toggler(config.prefer_youtube_fallback)
            .label("Prefer YouTube Music Fallback when playing Spotify tracks")
            .on_toggle(Message::SetPreferYoutubeFallback)
            .text_size(13),
    ]
    .spacing(12);

    let web_status_text = if spotify.web_api_connected {
        let who = spotify.profile_name.unwrap_or("Connected account");
        let tier_label = if spotify.lapsed_fallback {
            "Lapsed / 403 — serving SQLite cache + YTM Fallback"
        } else {
            match spotify.account_tier {
                SpotifyAccountTier::Premium => "Premium active",
                SpotifyAccountTier::Free => "Free tier — YTM Auto-Fallback active",
                SpotifyAccountTier::Unknown => "Connected",
            }
        };
        if spotify.pending_mutations > 0 {
            format!(
                "Library Web API: {who} ({tier_label}) • {} queued likes",
                spotify.pending_mutations
            )
        } else {
            format!("Library Web API: {who} ({tier_label})")
        }
    } else if spotify.pending_mutations > 0 {
        format!(
            "Library Web API: Not connected • {} queued likes waiting for sign-in",
            spotify.pending_mutations
        )
    } else {
        "Library Web API: Not connected — enter your personal Spotify Developer Client ID below."
            .to_string()
    };

    let playback_status_text = if spotify.playback_connected {
        "Native Playback (librespot): Connected (up to 320 kbps Ogg Vorbis; auto-falls back to YTM if Premium lapses)."
    } else {
        "Native Playback (librespot): Not connected — Spotify tracks will play seamlessly via Smart YouTube Music Fallback."
    };

    let mut web_actions = row![].spacing(8).align_y(Alignment::Center);
    if spotify.web_api_connected {
        web_actions = web_actions
            .push(
                button(
                    row![
                        icon_refresh(12.0, accent.on_primary),
                        text(if spotify.syncing { "Syncing..." } else { "Sync Library" })
                            .size(12)
                            .font(FONT_SEMIBOLD)
                            .color(accent.on_primary),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([8, 14])
                .style(primary_pill_button_style(accent))
                .on_press(Message::SyncSpotifyLibrary),
            )
            .push(
                button(text("Disconnect Library").size(12).font(FONT_MEDIUM))
                    .padding([8, 14])
                    .style(glass_button_style(false, accent))
                    .on_press(Message::DisconnectSpotifyWebApi),
            );
    } else {
        web_actions = web_actions.push(
            button(
                row![
                    icon_link(12.0, accent.on_primary),
                    text(if spotify.logging_in_web {
                        "Waiting for Browser..."
                    } else {
                        "Connect Library (Web API)"
                    })
                    .size(12)
                    .font(FONT_SEMIBOLD)
                    .color(accent.on_primary),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([8, 16])
            .style(primary_pill_button_style(accent))
            .on_press(Message::ConnectSpotifyWebApi),
        );
    }

    let playback_action = if spotify.playback_connected {
        button(text("Disconnect Playback").size(12).font(FONT_MEDIUM))
            .padding([8, 14])
            .style(glass_button_style(false, accent))
            .on_press(Message::DisconnectSpotifyPlayback)
    } else {
        button(
            text(if spotify.logging_in_playback {
                "Waiting for Browser..."
            } else {
                "Connect Native Playback (librespot)"
            })
            .size(12)
            .font(FONT_MEDIUM),
        )
        .padding([8, 14])
        .style(glass_button_style(false, accent))
        .on_press(Message::ConnectSpotifyPlayback)
    };

    let spotify_section = column![
        text("Spotify Premium & Smart Auto-Fallback")
            .size(16)
            .font(FONT_SEMIBOLD)
            .color(TEXT_PRIMARY),
        text(format!(
            "Create a Spotify Developer app with Redirect URI {SPOTIFY_WEB_API_REDIRECT_URI} (use 127.0.0.1, never localhost), paste your Client ID, and connect. Tokens are encrypted via Windows DPAPI."
        ))
        .size(12)
        .color(TEXT_SECONDARY),
        row![
            text_input(
                "Personal Spotify Developer Client ID...",
                spotify.client_id_input,
            )
            .on_input(Message::SpotifyClientIdChanged)
            .on_submit(Message::SaveSpotifyClientId)
            .style(glass_input_style(accent))
            .padding([9, 14])
            .width(Length::Fill),
            button(
                text("Save ID")
                    .size(12)
                    .font(FONT_SEMIBOLD)
                    .color(accent.on_primary)
            )
            .padding([9, 16])
            .style(primary_pill_button_style(accent))
            .on_press(Message::SaveSpotifyClientId),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        text(web_status_text).size(12).color(TEXT_PRIMARY),
        text(playback_status_text).size(12).color(TEXT_SECONDARY),
        if let Some(summary) = spotify.sync_summary {
            Element::from(text(summary).size(12).color(accent.light))
        } else {
            Element::from(space().height(0))
        },
        row![web_actions, playback_action]
            .spacing(10)
            .align_y(Alignment::Center)
            .wrap(),
    ]
    .spacing(10);

    let mut folder_rows = column![].spacing(8);
    if config.local_folders.is_empty() {
        folder_rows = folder_rows.push(
            container(
                text("No local folders added yet. Click \"Add Folder\" to index your music.")
                    .size(13)
                    .color(TEXT_MUTED),
            )
            .padding([12, 16])
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.045))),
                border: iced::border::rounded(14.0),
                ..Default::default()
            }),
        );
    } else {
        for folder in &config.local_folders {
            let label = folder.to_string_lossy().into_owned();
            folder_rows = folder_rows.push(
                container(
                    row![
                        icon_folder(16.0, ICON_MUTED),
                        text(label)
                            .size(13)
                            .font(FONT_MEDIUM)
                            .color(TEXT_PRIMARY)
                            .width(Length::Fill),
                        button(
                            row![
                                icon_trash(12.0, ICON_LIGHT),
                                text("Remove").size(12).font(FONT_MEDIUM)
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                        )
                        .padding([6, 12])
                        .style(glass_button_style(false, accent))
                        .on_press(Message::RemoveLocalFolder(folder.clone())),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(10),
                )
                .padding([10, 14])
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.055))),
                    border: iced::border::Border {
                        color: Color::from_rgba(1.0, 1.0, 1.0, 0.14),
                        width: 1.0,
                        radius: 14.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }
    }

    let local_library = column![
        row![
            text("Local Audio Folders")
                .size(16)
                .font(FONT_SEMIBOLD)
                .color(TEXT_PRIMARY),
            space().width(Length::Fill),
            button(
                row![
                    icon_plus(13.0, accent.on_primary),
                    text("Add Folder")
                        .size(12)
                        .font(FONT_SEMIBOLD)
                        .color(accent.on_primary)
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([8, 16])
            .style(primary_pill_button_style(accent))
            .on_press(Message::PickLocalFolder),
            button(
                row![
                    icon_refresh(13.0, ICON_LIGHT),
                    text(if scanning { "Scanning..." } else { "Rescan All" })
                        .size(12)
                        .font(FONT_MEDIUM),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([8, 16])
            .style(glass_button_style(false, accent))
            .on_press(Message::RescanLocalFolders),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        if let Some(summary) = scan_summary {
            Element::from(text(summary).size(12).color(TEXT_SECONDARY))
        } else {
            Element::from(space().height(0))
        },
        folder_rows,
    ]
    .spacing(12);

    let yt_dlp_status = if let Some(cfg_path) = &config.yt_dlp_path {
        if cfg_path.is_file() {
            format!("Configured fallback: {}", cfg_path.display())
        } else {
            format!(
                "Configured path missing: {} (will check PATH instead)",
                cfg_path.display()
            )
        }
    } else if let Some(found) = yt_dlp_detected {
        format!("Auto-detected on PATH: {}", found.display())
    } else {
        "Not detected on PATH — RustyPipe works anonymously by default. Install yt-dlp (`winget install yt-dlp.yt-dlp`) or pick yt-dlp.exe for anti-bot fallback.".to_string()
    };

    let mut ytm_actions = row![
        button(
            row![
                icon_folder(13.0, accent.on_primary),
                text("Select yt-dlp.exe")
                    .size(12)
                    .font(FONT_SEMIBOLD)
                    .color(accent.on_primary),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([8, 16])
        .style(primary_pill_button_style(accent))
        .on_press(Message::PickYtDlpBinary),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    if config.yt_dlp_path.is_some() {
        ytm_actions = ytm_actions.push(
            button(text("Clear").size(12).font(FONT_MEDIUM))
                .padding([8, 14])
                .style(glass_button_style(false, accent))
                .on_press(Message::ClearYtDlpBinary),
        );
    }

    let youtube_section = column![
        row![
            text("YouTube Music & yt-dlp Fallback")
                .size(16)
                .font(FONT_SEMIBOLD)
                .color(TEXT_PRIMARY),
            space().width(Length::Fill),
            ytm_actions,
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        text(yt_dlp_status).size(12).color(TEXT_SECONDARY),
    ]
    .spacing(10);

    let appearance_card = container(appearance.width(Length::Fill))
        .padding(18)
        .width(Length::Fill)
        .style(glass_card_style);

    let behavior_card = container(behavior.width(Length::Fill))
        .padding(18)
        .width(Length::Fill)
        .style(glass_card_style);

    let mut cloud_sync_col = column![
        text("Cloud Playlist Sync (E2EE • No Login)")
            .size(16)
            .font(FONT_SEMIBOLD)
            .color(TEXT_PRIMARY),
        text("Syncs your Spotify & YouTube Music playlists automatically between Desktop and iPhone using end-to-end AES-256-GCM encryption via a Cloudflare Workers + D1 relay. Local audio files on Desktop stay untouched.")
            .size(12)
            .color(TEXT_SECONDARY),
    ]
    .spacing(10);

    if cloud_sync.enabled {
        let vault_label = cloud_sync
            .vault_preview
            .map(|v| format!("Vault linked: {v} • Relay: {}", cloud_sync.relay_url_input))
            .unwrap_or_else(|| format!("Vault linked • Relay: {}", cloud_sync.relay_url_input));

        cloud_sync_col = cloud_sync_col.push(text(vault_label).size(12).color(TEXT_PRIMARY));

        if let Some(status) = cloud_sync.status_text {
            cloud_sync_col = cloud_sync_col.push(text(status).size(12).color(accent.light));
        }

        let mut qr_and_actions = row![].spacing(16).align_y(Alignment::Center);
        if let Some(handle) = cloud_sync.qr_handle {
            qr_and_actions = qr_and_actions.push(
                container(image(handle.clone()).width(172).height(172))
                    .padding(6)
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::WHITE)),
                        border: iced::border::rounded(14.0),
                        ..Default::default()
                    }),
            );
        }

        let mut right_actions = column![
            text("Scan this QR code in Lume Music iPhone → Settings → Cloud Playlist Sync, or copy the Sync Code below.")
                .size(12)
                .color(TEXT_SECONDARY),
            row![
                button(
                    row![
                        icon_refresh(12.0, accent.on_primary),
                        text(if cloud_sync.syncing { "Syncing..." } else { "Sync Now" })
                            .size(12)
                            .font(FONT_SEMIBOLD)
                            .color(accent.on_primary),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([8, 16])
                .style(primary_pill_button_style(accent))
                .on_press(Message::TriggerCloudSyncNow),
                button(text("Copy Sync Code").size(12).font(FONT_MEDIUM))
                    .padding([8, 14])
                    .style(glass_button_style(false, accent))
                    .on_press(Message::CopyCloudSyncCode),
                button(
                    text(if cloud_sync.show_code { "Hide Code" } else { "Show Code" })
                        .size(12)
                        .font(FONT_MEDIUM)
                )
                .padding([8, 14])
                .style(glass_button_style(false, accent))
                .on_press(Message::ToggleShowCloudSyncCode),
                button(
                    row![
                        icon_trash(12.0, ICON_LIGHT),
                        text("Unlink").size(12).font(FONT_MEDIUM),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([8, 14])
                .style(glass_button_style(false, accent))
                .on_press(Message::UnlinkCloudSync),
            ]
            .spacing(8)
            .wrap(),
            row![
                button(text("Overwrite Cloud (Use PC)").size(11).font(FONT_MEDIUM))
                    .padding([6, 12])
                    .style(glass_button_style(false, accent))
                    .on_press(Message::TriggerCloudSyncForcePush),
                button(text("Follow Cloud (Replace PC)").size(11).font(FONT_MEDIUM))
                    .padding([6, 12])
                    .style(glass_button_style(false, accent))
                    .on_press(Message::TriggerCloudSyncPullReplace),
            ]
            .spacing(8)
            .wrap(),
        ]
        .spacing(10)
        .width(Length::Fill);

        if cloud_sync.show_code {
            if let Some(code) = cloud_sync.raw_code {
                right_actions = right_actions.push(
                    container(text(code).size(11).color(TEXT_PRIMARY))
                        .padding([8, 12])
                        .width(Length::Fill)
                        .style(|_| container::Style {
                            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.32))),
                            border: iced::border::rounded(10.0),
                            ..Default::default()
                        }),
                );
            }
        }

        qr_and_actions = qr_and_actions.push(right_actions);
        cloud_sync_col = cloud_sync_col.push(qr_and_actions);
    } else {
        cloud_sync_col = cloud_sync_col
            .push(
                row![
                    text_input(
                        "Cloudflare Worker Relay URL (e.g. https://lume-sync-relay.<subd>.workers.dev)",
                        cloud_sync.relay_url_input,
                    )
                    .on_input(Message::SyncRelayUrlChanged)
                    .on_submit(Message::GenerateCloudSyncKey)
                    .style(glass_input_style(accent))
                    .padding([9, 14])
                    .width(Length::Fill),
                    button(
                        row![
                            icon_plus(12.0, accent.on_primary),
                            text("Generate Sync Key")
                                .size(12)
                                .font(FONT_SEMIBOLD)
                                .color(accent.on_primary),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .padding([9, 16])
                    .style(primary_pill_button_style(accent))
                    .on_press(Message::GenerateCloudSyncKey),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .push(
                row![
                    text_input(
                        "Or paste an existing Sync Code (lume-sync-v1:...) from another device...",
                        cloud_sync.link_code_input,
                    )
                    .on_input(Message::SyncLinkCodeChanged)
                    .on_submit(Message::LinkCloudSyncCode)
                    .style(glass_input_style(accent))
                    .padding([9, 14])
                    .width(Length::Fill),
                    button(
                        row![
                            icon_link(12.0, ICON_LIGHT),
                            text("Link & Merge").size(12).font(FONT_MEDIUM),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .padding([9, 14])
                    .style(glass_button_style(false, accent))
                    .on_press(Message::LinkCloudSyncCode),
                    button(text("Link & Follow Cloud").size(12).font(FONT_MEDIUM))
                        .padding([9, 14])
                        .style(glass_button_style(false, accent))
                        .on_press(Message::LinkCloudSyncCodeReplace),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );

        if let Some(status) = cloud_sync.status_text {
            cloud_sync_col = cloud_sync_col.push(text(status).size(12).color(accent.light));
        }
    }

    let cloud_sync_card = container(cloud_sync_col.width(Length::Fill))
        .padding(18)
        .width(Length::Fill)
        .style(glass_card_style);

    let spotify_card = container(spotify_section.width(Length::Fill))
        .padding(18)
        .width(Length::Fill)
        .style(glass_card_style);

    let youtube_card = container(youtube_section.width(Length::Fill))
        .padding(18)
        .width(Length::Fill)
        .style(glass_card_style);

    let local_library_card = container(local_library.width(Length::Fill))
        .padding(18)
        .width(Length::Fill)
        .style(glass_card_style);

    glass_panel(
        scrollable(
            column![
                text("Settings").size(24).font(FONT_BOLD).color(TEXT_PRIMARY),
                cloud_sync_card,
                appearance_card,
                behavior_card,
                spotify_card,
                youtube_card,
                local_library_card,
            ]
            .spacing(16)
            .padding(20),
        )
        .direction(scrollable::Direction::Vertical(hidden_scrollbar()))
        .style(thin_scrollable_style)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
