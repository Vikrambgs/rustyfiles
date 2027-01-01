//! Compact Omnibar Filter popover, scope model, and combined search pill.
//!
//! Search itself uses the classic inline Omnibar input (`self.search`): typing filters the open
//! folder live, `Enter` keeps the search in the active scope (`CurrentFolder` by default), and
//! `Ctrl+Enter` switches to recursive `Subfolders` search. The slim recent-searches list appears
//! beneath the Omnibar when empty. This popover stays hidden unless the user clicks the Filter
//! button (`omni-filter`, right beside Search inside the Omnibar); every chip toggles its
//! Everything-style macro (`kind:image`, `ext:pdf`, `size:>1mb`, `dm:7d`, `tag:Work`, `file:`)
//! directly inside `self.search`.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use rf_core::Entry;
use rf_core::query::{DateFilter, DatePreset, EntryFilter, Query, SizePreset, SizeSpec};
use rf_ui::tokens::icon;
use rf_ui::{Icon, IconName as L, h_flex, v_flex};

use crate::t;
use crate::theme::{self, Palette};
use crate::workspace::Workspace;

pub(crate) const POPOVER_WIDTH: f32 = 420.;
pub(crate) const LIVE_SEARCH_SUBFOLDERS_MS: u64 = 350;
pub(crate) const LIVE_SEARCH_EVERYWHERE_MS: u64 = 450;
const SCOPE_POPOVER_WIDTH: f32 = 244.;
const EXTS_SHOWN: usize = 24;
const CHIPS_MAX_H: f32 = 76.;

/// Returns whether live search while typing is active for `scope` given the optional session override
/// (`None` follows the mode default / Settings: `CurrentFolder` filters live in memory; `Subfolders` and
/// `Everywhere` follow their Settings switches. `Some(true)` forces on everywhere; `Some(false)` pauses
/// live search for this session).
pub(crate) fn live_search_enabled(
    scope: SearchScope,
    override_state: Option<bool>,
    subfolders_setting: bool,
    everywhere_setting: bool,
) -> bool {
    match override_state {
        Some(on) => on,
        None => match scope {
            SearchScope::CurrentFolder => true,
            SearchScope::Subfolders => subfolders_setting,
            SearchScope::Everywhere => everywhere_setting,
        },
    }
}

/// Returns the debounce delay before a background live search should run while typing, or `None`
/// when typing should only filter in memory (`CurrentFolder`), wait for Enter, or wait for more input.
pub(crate) fn live_search_delay_ms(
    scope: SearchScope,
    override_state: Option<bool>,
    subfolders_setting: bool,
    everywhere_setting: bool,
    query_chars: usize,
    has_macro: bool,
) -> Option<u64> {
    if !live_search_enabled(scope, override_state, subfolders_setting, everywhere_setting) {
        return None;
    }
    match scope {
        SearchScope::CurrentFolder => None,
        SearchScope::Subfolders => (has_macro || query_chars >= 2).then_some(LIVE_SEARCH_SUBFOLDERS_MS),
        SearchScope::Everywhere => (has_macro || query_chars >= 3).then_some(LIVE_SEARCH_EVERYWHERE_MS),
    }
}

/// Where the unified query runs, shown clearly on both the inline scope badge and the collapsed pill.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum SearchScope {
    #[default]
    CurrentFolder,
    Subfolders,
    Everywhere,
}

impl SearchScope {
    pub(crate) const ALL: [Self; 3] = [Self::CurrentFolder, Self::Subfolders, Self::Everywhere];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CurrentFolder => t!("Bu klasör"),
            Self::Subfolders => t!("Alt klasörler"),
            Self::Everywhere => t!("Her yerde ara"),
        }
    }

    pub(crate) fn icon(self) -> L {
        match self {
            Self::CurrentFolder => L::Folder,
            Self::Subfolders => L::FolderSearch,
            Self::Everywhere => L::Network,
        }
    }

    pub(crate) fn from_location(loc: &rf_core::Location) -> Self {
        match loc {
            rf_core::Location::Search { root, .. } if root.as_os_str().is_empty() => Self::Everywhere,
            rf_core::Location::Search { .. } => Self::Subfolders,
            _ => Self::CurrentFolder,
        }
    }
}

/// The 7 file-type choices shown inside the Filter popover (matching `search_kinds::canonical_kind`).
const KINDS: [(&str, L); 7] = [
    ("image", L::Image),
    ("video", L::FileVideoCamera),
    ("audio", L::Music),
    ("model", L::Package),
    ("document", L::FileText),
    ("archive", L::FileArchive),
    ("code", L::FileCode),
];

/// Parses `raw` using the app's localized kind synonyms (`tür:resim`, `art:=video`, `kind:model`).
pub(crate) fn parse_query(raw: &str) -> Query {
    Query::parse_with(raw, &crate::search_kinds::canonical_kind)
}

/// Combined syntax text shown inside the single Omnibar pill after leaving search mode.
pub(crate) fn chip_summary(query: &Query) -> String {
    query.to_syntax()
}

fn kind_label(canon: &str) -> &'static str {
    match canon {
        "image" => t!("Resimler"),
        "video" => t!("Videolar"),
        "audio" => t!("Sesler"),
        "model" => t!("3B modeller"),
        "document" => t!("Belgeler"),
        "archive" => t!("Arşivler"),
        "code" => t!("Kod"),
        "program" => t!("Uygulamalar"),
        "text" => t!("Metin"),
        "spreadsheet" => t!("Tablolar"),
        "pdf" => "PDF",
        _ => t!("Tür"),
    }
}

fn date_preset_label(preset: DatePreset) -> &'static str {
    match preset {
        DatePreset::Day => t!("Son 24 saat"),
        DatePreset::Week => t!("Son 7 gün"),
        DatePreset::Month => t!("Son 30 gün"),
        DatePreset::Quarter => t!("Son 90 gün"),
        DatePreset::Year => t!("Son 1 yıl"),
    }
}

fn size_preset_label(preset: SizePreset) -> &'static str {
    match preset {
        SizePreset::Tiny => t!("100 KB'tan küçük"),
        SizePreset::Small => t!("100 KB - 1 MB"),
        SizePreset::Medium => t!("1-10 MB"),
        SizePreset::Large => t!("10-100 MB"),
        SizePreset::Huge => t!("100 MB'tan büyük"),
    }
}

fn mutate_query(me: &WeakEntity<Workspace>, f: impl Fn(&mut Query) + 'static) -> impl Fn(&mut Window, &mut App) + 'static {
    let me = me.clone();
    move |window, cx| {
        let _ = me.update(cx, |ws, cx| {
            let mut q = parse_query(&ws.search.read(cx).value());
            f(&mut q);
            ws.apply_unified_query_text(q.to_syntax(), window, cx);
        });
    }
}

/// Top extensions in the open folder, most common first; active extensions stay visible so they can be removed.
fn extensions_of(entries: &[Entry], query: &Query) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for e in entries.iter().filter(|e| !e.is_dir() && !e.ext.is_empty()) {
        *counts.entry(&*e.ext).or_default() += 1;
    }
    let mut found: Vec<(&str, usize)> = counts.into_iter().collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut out: Vec<String> = found.into_iter().take(EXTS_SHOWN).map(|(e, _)| e.to_string()).collect();
    for e in query.exts.iter().chain(&query.not_exts) {
        if !out.contains(e) {
            out.push(e.clone());
        }
    }
    out
}

/// Compiles `query` into `rf_core::query::CompiledFilter`, resolving tag ids against `tags`.
pub(crate) fn compile_filter(
    raw: &str,
    anchor_ms: i64,
    keep_folders: bool,
    location: &rf_core::Location,
    tags: &rf_core::tags::TagStore,
) -> Option<rf_core::query::CompiledFilter> {
    let query = parse_query(raw);
    if query.is_empty() {
        return None;
    }
    let compiled = Arc::new(query.compile(anchor_ms, keep_folders, &crate::search_kinds::exts_for_kind));
    let (tagged_names, tagged_paths, invert_tagged) = if compiled.needs_tags() {
        let want = |ids: &[u32]| {
            let names: Vec<String> = ids
                .iter()
                .filter_map(|id| tags.defs.iter().find(|d| d.id == *id))
                .flat_map(|d| [d.name.clone(), crate::i18n::td(&d.name).to_string()])
                .collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            compiled.matches_tag_names(&refs)
        };
        if let rf_core::Location::Path(dir) = location {
            let names = tags
                .tagged_in(dir)
                .filter(|item| if query.untagged { !item.tags.is_empty() } else { want(&item.tags) })
                .filter_map(|item| item.path.file_name().map(|n| n.to_string_lossy().to_lowercase()))
                .collect();
            (Some(Arc::new(names)), None, query.untagged)
        } else {
            let paths = tags
                .items
                .values()
                .filter(|item| if query.untagged { !item.tags.is_empty() } else { want(&item.tags) })
                .map(|item| rf_core::navtree::norm(&item.path))
                .collect();
            (None, Some(Arc::new(paths)), query.untagged)
        }
    } else {
        (None, None, false)
    };
    Some(rf_core::query::CompiledFilter { query, anchor_ms, keep_folders, compiled, tagged_names, tagged_paths, invert_tagged })
}

fn section_title(text: &'static str, p: &Palette) -> Div {
    div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).child(text)
}

fn chip_btn(
    id: ElementId,
    label: impl Into<SharedString>,
    on: bool,
    sign: Option<AnyElement>,
    p: &Palette,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let hover = p.hover;
    rf_ui::a11y::toggle_button(h_flex().id(id), label.clone(), on)
        .h(px(24.))
        .px_2()
        .gap_1p5()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .border_1()
        .border_color(if on { p.accent } else { p.divider })
        .text_xs()
        .when(on, |d| d.bg(p.selection))
        .hover(move |d| d.bg(hover))
        .cursor_pointer()
        .children(sign)
        .child(label)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| run(window, cx))
}

impl Workspace {
    pub(crate) fn omnibar_filter_button(
        &self,
        track_bounds: bool,
        active_count: usize,
        size_px: Pixels,
        popups_open: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.filter_panel_open || active_count > 0;
        let tip = if active_count > 0 {
            t!("{count} filtre").replace("{count}", &active_count.to_string())
        } else {
            t!("Filtrele").to_string()
        };
        let tip_label = SharedString::from(tip);
        let modes = p.toggle_colors(p.text_secondary);
        let icon = Icon::new(L::ListFilter).size(px(15.)).into_any_element();
        let reported = self.filter_btn_bounds.clone();
        div()
            .relative()
            .flex_shrink_0()
            .when(track_bounds, |d| {
                d.child(canvas(move |b, _, _| reported.set(b), |_, _, _, _| ()).absolute().inset_0())
            })
            .child(
                modes
                    .button("omni-filter", t!("Filtrele"), on, true, Some(icon), cx.listener(|this, _, window, cx| {
                        this.toggle_filter_popover(window, cx);
                    }))
                    .size(size_px)
                    .when(!popups_open, |d| d.tooltip(move |_, cx| rf_ui::tooltip::text(tip_label.clone(), cx)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            )
            .when(active_count > 0, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(3.))
                        .right(px(3.))
                        .size(px(7.))
                        .rounded_full()
                        .bg(p.accent),
                )
            })
            .into_any_element()
    }

    pub(crate) fn render_omnibar_chip(
        &self,
        raw: &str,
        scope: SearchScope,
        compact: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let q = parse_query(raw);
        let summary = chip_summary(&q);
        if summary.is_empty() {
            return None;
        }
        let full_tip = SharedString::from(format!("{} — {summary}", scope.label()));
        let nested = scope != SearchScope::CurrentFolder;
        Some(
            rf_ui::a11y::button(h_flex().id("search-chip"), t!("Arama ve filtreleri düzenle"))
                .when(!compact, |d| d.flex_shrink_0())
                .when(compact, |d| d.flex_shrink(1.).min_w(px(48.)))
                .max_w(px(260.))
                .h(px(24.))
                .pl_2()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .bg(p.selection)
                .when(nested, |d| d.border_1().border_color(p.accent))
                .text_xs()
                .tooltip(move |_, cx| rf_ui::tooltip::text(full_tip.clone(), cx))
                .child(Icon::new(scope.icon()).size(icon::XS).text_color(if nested { p.accent } else { p.text_secondary }))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(summary))
                .child(
                    rf_ui::a11y::button(div().id("search-chip-x"), t!("Temizle"))
                        .size(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .child(Icon::new(L::X).size(px(11.)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| this.exit_search(window, cx))),
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| this.enter_search(window, cx)))
                .into_any_element(),
        )
    }

    /// Compact chip-only Filter popover, hidden unless the user clicks the Filter button.
    pub(crate) fn render_filter_popover(
        &mut self,
        top_px: f32,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.filter_panel_open {
            return None;
        }
        let vw = f32::from(window.viewport_size().width);
        let vh = f32::from(window.viewport_size().height);
        let width = POPOVER_WIDTH.min((vw - 16.).max(240.));
        let max_h = (vh - top_px - 16.).max(180.);
        let raw = self.search.read(cx).value().to_string();
        let query = parse_query(&raw);
        let me = cx.entity().downgrade();
        let tab = self.active_tab().clone();
        let entries_exts = extensions_of(&tab.read(cx).entries, &query);
        let tags = cx.global::<crate::tags::Tags>().0.defs.clone();
        let inverted = query.types_inverted();
        let date_val = query.created.or(query.modified);
        let by_created = query.created.is_some();

        let header = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::ListFilter).size(icon::SM).text_color(p.text_secondary))
            .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Filtrele")))
            .when(query.active_filter_count() > 0, |d| {
                d.child(chip_btn("sfp-clear".into(), t!("Temizle"), false, None, p, mutate_query(&me, Query::clear_filters)))
            })
            .child(
                rf_ui::a11y::button(h_flex().id("sfp-close"), t!("Kapat"))
                    .size(px(24.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .hover(|d| d.bg(p.hover))
                    .cursor_pointer()
                    .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filter_panel_open = false;
                        cx.notify();
                    })),
            );

        let type_chips = KINDS.into_iter().enumerate().map(|(i, (canon, icon_name))| {
            let on = query.kinds.iter().any(|k| k == canon) || query.not_kinds.iter().any(|k| k == canon);
            let sign = Icon::new(icon_name).size(icon::SM).text_color(if on { p.accent } else { p.text_secondary }).into_any_element();
            chip_btn(("sfp-kind", i).into(), kind_label(canon), on, Some(sign), p, mutate_query(&me, move |q| q.toggle_kind(canon)))
        });

        let ext_chips = entries_exts.iter().enumerate().map(|(i, ext)| {
            let on = query.exts.contains(ext) || query.not_exts.contains(ext);
            let chosen = ext.clone();
            chip_btn(("sfp-ext", i).into(), ext.clone(), on, None, p, mutate_query(&me, move |q| q.toggle_ext(&chosen)))
        });

        let date_chips = DatePreset::ALL.into_iter().enumerate().map(|(i, preset)| {
            let on = date_val == Some(DateFilter::Preset(preset));
            chip_btn(("sfp-date", i).into(), date_preset_label(preset), on, None, p, mutate_query(&me, move |q| {
                let cur = q.created.or(q.modified);
                let next = if cur == Some(DateFilter::Preset(preset)) { None } else { Some(preset) };
                q.set_date(next, q.created.is_some());
            }))
        });

        let size_chips = SizePreset::ALL.into_iter().enumerate().map(|(i, preset)| {
            let on = query.sizes.contains(&SizeSpec::Preset(preset));
            chip_btn(("sfp-size", i).into(), size_preset_label(preset), on, None, p, mutate_query(&me, move |q| q.toggle_size(preset)))
        });

        let tag_chips = tags.iter().map(|tag| {
            let display = crate::i18n::td(&tag.name).to_string();
            let raw_name = tag.name.clone();
            let on = query.tags.iter().any(|t| t.eq_ignore_ascii_case(&raw_name) || t.eq_ignore_ascii_case(&display));
            let dot = div().size(px(9.)).rounded_full().bg(crate::tags::color(tag.color)).into_any_element();
            chip_btn(("sfp-tag", tag.id as usize).into(), display, on, Some(dot), p, mutate_query(&me, move |q| q.toggle_tag(&raw_name)))
        });

        let body = v_flex()
            .id("sfp-body")
            .px_3()
            .py_2()
            .gap_2()
            .overflow_y_scroll()
            .max_h(px((max_h - 46.).max(120.)))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .items_center()
                            .child(section_title(t!("Tür"), p).flex_1())
                            .child(chip_btn("sfp-hide-types".into(), t!("Seçilen türleri gizle"), inverted, None, p, mutate_query(&me, Query::flip_types_inverted))),
                    )
                    .child(h_flex().gap_1().flex_wrap().children(type_chips)),
            )
            .when(!entries_exts.is_empty(), |d| {
                d.child(
                    v_flex()
                        .gap_1()
                        .child(section_title(t!("Bu klasördeki uzantılar"), p))
                        .child(h_flex().id("sfp-exts").gap_1().flex_wrap().max_h(px(CHIPS_MAX_H)).overflow_y_scroll().children(ext_chips)),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .items_center()
                            .child(section_title(t!("Tarih"), p).flex_1())
                            .child(chip_btn("sfp-by-created".into(), t!("Oluşturma tarihine göre"), by_created, None, p, mutate_query(&me, Query::toggle_by_created))),
                    )
                    .child(h_flex().gap_1().flex_wrap().children(date_chips)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(section_title(t!("Boyut"), p))
                    .child(h_flex().gap_1().flex_wrap().children(size_chips)),
            )
            .when(!tags.is_empty(), |d| {
                d.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .child(section_title(t!("Etiketler"), p).flex_1())
                                .child(chip_btn("sfp-all-tags".into(), t!("Seçilen etiketlerin tümü bulunsun"), query.all_tags, None, p, mutate_query(&me, Query::toggle_all_tags))),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .flex_wrap()
                                .children(tag_chips)
                                .child(chip_btn("sfp-untagged".into(), t!("Etiketsiz"), query.untagged, None, p, mutate_query(&me, Query::toggle_untagged))),
                        ),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(section_title(t!("Öğeler"), p))
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child(chip_btn("sfp-item-any".into(), t!("Tümü"), query.entry == EntryFilter::Any, None, p, mutate_query(&me, |q| q.entry = EntryFilter::Any)))
                            .child(chip_btn("sfp-item-file".into(), t!("Yalnızca dosyalar"), query.entry == EntryFilter::FilesOnly, None, p, mutate_query(&me, |q| q.entry = EntryFilter::FilesOnly)))
                            .child(chip_btn("sfp-item-dir".into(), t!("Yalnızca klasörler"), query.entry == EntryFilter::FoldersOnly, None, p, mutate_query(&me, |q| q.entry = EntryFilter::FoldersOnly))),
                    ),
            );

        let panel = rf_ui::tokens::raised(v_flex())
            .id("filter-popover")
            .w(px(width))
            .max_h(px(max_h))
            .bg(p.card_bg)
            .border_color(p.border)
            .overflow_hidden()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                if !crate::fluent_menu::is_open(cx) && !this.dialog_keyboard.open {
                    // Clicking the Filter button itself lets its click handler toggle the popover closed.
                    if this.filter_btn_bounds.get().contains(&ev.position) {
                        return;
                    }
                    this.filter_panel_open = false;
                    cx.notify();
                }
            }))
            .child(header)
            .child(body);

        let wrapped = div().absolute().top(px(top_px)).right(px(12.)).child(panel);
        Some(deferred(wrapped).with_priority(3).into_any_element())
    }

    /// Compact in-window popover anchored directly to `omni-scope`'s wrapper so it opens in place on the first frame.
    /// Each row keeps its original scope icon on the left and shows the check mark on the extreme right.
    pub(crate) fn render_scope_popover(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.scope_menu_open {
            return None;
        }
        let on_cloud = self.active_tab().read(cx).location().cloud_address().is_some();
        let cur = self.search_scope;
        let hover = p.hover;
        let rows = SearchScope::ALL
            .into_iter()
            .filter(|s| !on_cloud || *s == SearchScope::CurrentFolder)
            .enumerate()
            .map(|(i, s)| {
                let active = cur == s;
                let hint = match s {
                    SearchScope::CurrentFolder => Some("Enter"),
                    SearchScope::Subfolders => Some("Ctrl+Enter"),
                    SearchScope::Everywhere => None,
                };
                rf_ui::a11y::button(h_flex().id(("scope-opt", i)), s.label())
                    .w_full()
                    .h(px(30.))
                    .px_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .when(active, |d| d.bg(p.selection))
                    .hover(move |d| d.bg(hover))
                    .cursor_pointer()
                    .child(
                        div()
                            .w(px(16.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(s.icon()).size(icon::SM).text_color(if active { p.accent } else { p.text_secondary })),
                    )
                    .child(div().flex_1().min_w_0().whitespace_nowrap().text_xs().text_color(p.text).child(s.label()))
                    .when_some(hint, |d, h| {
                        d.child(div().flex_shrink_0().text_xs().text_color(p.text_tertiary).child(h))
                    })
                    .child(
                        div()
                            .w(px(16.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(active, |d| d.child(Icon::new(L::Check).size(icon::SM).text_color(p.accent))),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.scope_menu_open = false;
                        this.set_search_scope(s, window, cx);
                    }))
            });

        let panel = rf_ui::tokens::raised(v_flex())
            .id("scope-popover")
            .w(px(SCOPE_POPOVER_WIDTH))
            .p_1()
            .gap_0p5()
            .bg(p.card_bg)
            .border_color(p.border)
            .overflow_hidden()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                if !crate::fluent_menu::is_open(cx) && !this.dialog_keyboard.open {
                    // Clicking the scope button itself lets its click handler toggle the popover closed.
                    if this.scope_btn_bounds.get().contains(&ev.position) {
                        return;
                    }
                    this.scope_menu_open = false;
                    cx.notify();
                }
            }))
            .children(rows);

        Some(
            div()
                .absolute()
                .top(px(28.))
                .left_0()
                .child(deferred(anchored().snap_to_window().child(panel)).with_priority(3))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    // Named explicitly because `gpui::*` brings its own `#[test]` attribute macro.
    use super::{
        LIVE_SEARCH_EVERYWHERE_MS, LIVE_SEARCH_SUBFOLDERS_MS, SearchScope, chip_summary, extensions_of,
        live_search_delay_ms, live_search_enabled, parse_query,
    };
    use rf_core::{Entry, EntryKind, Location};

    #[test]
    fn scope_of_location_distinguishes_folder_subfolders_and_everywhere() {
        assert_eq!(SearchScope::from_location(&Location::Path("C:\\a".into())), SearchScope::CurrentFolder);
        assert_eq!(
            SearchScope::from_location(&Location::Search { root: "C:\\a".into(), query: "x".into() }),
            SearchScope::Subfolders
        );
        assert_eq!(
            SearchScope::from_location(&Location::Search { root: "".into(), query: "x".into() }),
            SearchScope::Everywhere
        );
    }

    #[test]
    fn chip_summary_shows_combined_macro_text() {
        assert_eq!(chip_summary(&parse_query("")), "");
        assert_eq!(chip_summary(&parse_query("report")), "report");
        assert_eq!(chip_summary(&parse_query("kind:image")), "kind:image");
        assert_eq!(chip_summary(&parse_query("report kind:image size:>1mb")), "report kind:image size:>1mb");
    }

    #[test]
    fn folder_extensions_sort_by_frequency_and_keep_chosen_ones() {
        let file = |name: &str| Entry::new(name, EntryKind::File, 1, 0, 0, 0);
        let entries = [file("a.png"), file("b.fbx"), file("c.FBX"), file("README")];
        let q = parse_query("ext:wav");
        assert_eq!(extensions_of(&entries, &q), ["fbx", "png", "wav"]);
    }

    #[test]
    fn live_search_delay_respects_scope_settings_override_and_min_length() {
        // Icon / enabled state follows the active mode's default/Setting when override is None, and honors explicit Some(true/false).
        assert!(live_search_enabled(SearchScope::CurrentFolder, None, false, false));
        assert!(live_search_enabled(SearchScope::CurrentFolder, Some(true), false, false));
        assert!(!live_search_enabled(SearchScope::CurrentFolder, Some(false), true, true));
        assert!(live_search_enabled(SearchScope::Subfolders, None, true, false));
        assert!(!live_search_enabled(SearchScope::Subfolders, None, false, true));
        assert!(!live_search_enabled(SearchScope::Subfolders, Some(false), true, true));
        assert!(live_search_enabled(SearchScope::Everywhere, None, false, true));
        assert!(!live_search_enabled(SearchScope::Everywhere, None, true, false));
        assert!(!live_search_enabled(SearchScope::Everywhere, Some(false), true, true));

        // Current folder already filters in memory; never schedules background live search.
        assert_eq!(live_search_delay_ms(SearchScope::CurrentFolder, Some(true), true, true, 5, true), None);

        // Off by default without override.
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, None, false, false, 4, false), None);
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, None, false, false, 4, false), None);

        // Independent settings per scope.
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, None, true, false, 2, false), Some(LIVE_SEARCH_SUBFOLDERS_MS));
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, None, true, false, 5, false), None);
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, None, false, true, 3, false), Some(LIVE_SEARCH_EVERYWHERE_MS));
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, None, false, true, 5, false), None);

        // Single-char bare text is skipped; active macros bypass min length.
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, Some(true), false, false, 1, false), None);
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, Some(true), false, false, 2, false), None);
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, Some(true), false, false, 0, true), Some(LIVE_SEARCH_SUBFOLDERS_MS));
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, Some(true), false, false, 1, true), Some(LIVE_SEARCH_EVERYWHERE_MS));

        // Override enables both scopes even when both Settings switches are off, and pauses even when on.
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, Some(true), false, false, 2, false), Some(LIVE_SEARCH_SUBFOLDERS_MS));
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, Some(true), false, false, 3, false), Some(LIVE_SEARCH_EVERYWHERE_MS));
        assert_eq!(live_search_delay_ms(SearchScope::Subfolders, Some(false), true, true, 5, true), None);
        assert_eq!(live_search_delay_ms(SearchScope::Everywhere, Some(false), true, true, 5, true), None);
    }
}
