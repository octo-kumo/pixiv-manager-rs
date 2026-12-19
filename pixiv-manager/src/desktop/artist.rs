//! The profile is supplementary. The gallery can open while Pixiv's user
//! details and the provider portrait are still on their way.
use super::*;
use chrome::{accent, caption, row};
use gpui_kit::component::{avatar::Avatar, Disableable};
use pixivj_rs::model::{Author, Profile};

#[derive(Clone)]
pub(super) struct Artist {
    pub user: Author,
    pub details: Profile,
    portrait: Option<std::path::PathBuf>,
    expanded: bool,
}

impl Artist {
    pub fn new(user: Author, details: Profile) -> Self {
        Self {
            user,
            details,
            portrait: None,
            expanded: false,
        }
    }
}

impl Desktop {
    pub(super) fn load_artist(&mut self, id: u64, cx: &mut Context<Self>) {
        let fallback = self
            .library
            .catalog
            .documents
            .iter()
            .filter_map(|d| d.work.user.as_ref())
            .find(|u| u.id == id)
            .cloned();
        self.browser.profile = fallback
            .clone()
            .map(|user| Artist::new(user, Profile::default()));
        if self.library.warning.is_some() {
            return;
        }
        let session = self.browser.client.clone();
        let settings = self.preferences.clone();
        cx.spawn(async move |this, cx| {
            let profile = cx
                .background_executor()
                .spawn(async move {
                    feeds::runtime().block_on(async {
                        let mut client = session.lock().await.image_worker(&settings);
                        let mut artist = match client.artist_profile(id).await {
                            Some(d) if d.user.id == id => Artist::new(d.user, d.profile),
                            _ => Artist::new(fallback?, Profile::default()),
                        };
                        if let Some(url) = artist
                            .user
                            .profile_image_urls
                            .as_ref()
                            .and_then(|p| p.medium.clone())
                        {
                            artist.portrait = client
                                .previews(&settings, vec![(id, url)], HashSet::new)
                                .await
                                .remove(&id);
                        }
                        Some(artist)
                    })
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                if d.browser.feed == Some(Feed::Artist(id)) {
                    if let Some(mut profile) = profile {
                        profile.expanded = d.browser.profile.as_ref().is_some_and(|p| p.expanded);
                        d.browser.profile = Some(profile);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn artist_header(&self, artist: &Artist, width: f32, cx: &Context<Self>) -> Div {
        let user = &artist.user;
        let id = user.id;
        let provider = media::provider_of(id);
        let profile = provider.artist_url(id);
        let details = &artist.details;
        let bio = user.comment.as_deref().unwrap_or_default().trim();
        let site = details
            .webpage
            .as_deref()
            .and_then(|url| reqwest::Url::parse(url).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some());
        let account = user
            .account
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!("@{}", s.trim_start_matches('@')))
            .unwrap_or_else(|| format!("#{}", media::native_id(id)));
        let mut metadata = vec![account];
        for s in [&details.job, &details.region].into_iter().flatten() {
            if !s.trim().is_empty() {
                metadata.push(s.trim().to_owned());
            }
        }
        let compact = width < 490.;
        let mut header = row()
            .gap_3()
            .child(
                Avatar::new()
                    .name(user.name.clone())
                    .with_size(px(if compact { 36. } else { 48. }))
                    .when_some(artist.portrait.clone(), |a, path| a.src(path)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_ellipsis()
                                    .child(user.name.clone()),
                            )
                            .child(
                                Icon::default()
                                    .data(provider.gallery_icon())
                                    .size(px(15.))
                                    .text_color(accent(cx)),
                            ),
                    )
                    .child(caption(metadata.join("  ·  "), cx).text_ellipsis()),
            );
        if !bio.is_empty() || site.is_some() {
            header = header.child(
                Button::new("artist-about")
                    .small()
                    .ghost()
                    .when(!compact, |b| b.label("About"))
                    .tooltip("Artist details")
                    .icon(if artist.expanded {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .on_click(cx.listener(|d, _, _, cx| {
                        if let Some(artist) = &mut d.browser.profile {
                            artist.expanded = !artist.expanded;
                        }
                        cx.notify();
                    })),
            );
        }
        if media::is_pixiv(id) && self.library.warning.is_none() {
            if let Some(hit) = self.hits.first() {
                let following = self
                    .browser
                    .follows
                    .get(&id)
                    .copied()
                    .unwrap_or(user.followed());
                header = header.child(
                    Button::new("artist-follow")
                        .small()
                        .outline()
                        .selected(following)
                        .disabled(self.browser.mutations.contains(&hit.key.id))
                        .label(if following { "Following" } else { "Follow" })
                        .tooltip(if following {
                            "Unfollow artist"
                        } else {
                            "Follow artist"
                        })
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.action(0, 0, feeds::Action::Follow(id, !following), cx)
                        })),
                );
            }
        }
        header = header.child(
            Button::new("artist-web")
                .small()
                .ghost()
                .icon(IconName::ExternalLink)
                .tooltip("Open artist profile")
                .on_click(move |_, _, cx| cx.open_url(&profile)),
        );
        let mut card = div()
            .flex_shrink_0()
            .px_4()
            .py_3()
            .bg(accent(cx).opacity(0.06))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(header);
        if artist.expanded {
            let mut about = div()
                .id("artist-bio")
                .mt_2()
                .max_h(px(112.))
                .overflow_y_scroll()
                .text_sm();
            if !bio.is_empty() {
                about = about.child(if media::is_pixiv(id) {
                    viewer::plain_caption(bio)
                } else {
                    bio.into()
                });
            }
            if let Some(url) = site {
                about = about.child(
                    Button::new("artist-site")
                        .small()
                        .ghost()
                        .label(url.host_str().unwrap_or_default().to_owned())
                        .icon(IconName::ExternalLink)
                        .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                );
            }
            card = card.child(about);
        }
        card
    }
}
