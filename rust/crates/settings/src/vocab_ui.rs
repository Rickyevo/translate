//! Standalone pure-Rust Vocabulary & Offline Dictionary manager (`Translate.exe --vocab`).
//! - Seamless frameless window (NO titlebar divider), opens to foreground (on-demand Pin toggle).
//! - Unified top search bar with magnifying glass icon; placeholder hides on focus (zero IME overlap).
//! - Full lossless open-source ECDICT (770k EN entries via Windows Cabinet.dll LZMS, 0 B idle RAM)
//!   + CC-CEDICT (112k ZH entries, grouped by headword: 1 word = 1 entry).
//! - Compact Oxford/Eudic-style reading showcase card with daily recommendation empty state.

use crate::win_chrome;
use parking_lot::Mutex;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use translate_shared::dict::{format_tags, parse_exchange, split_pos_lines, LocalDict, RichDictEntry};
use translate_shared::vocab::{db_path, infer_kind, next_mastery, VocabDb, VocabEntry, VocabFilter};

slint::slint! {
    import { ScrollView } from "std-widgets.slint";

    export struct DictListRow {
        word: string,
        phonetic: string,
        summary: string,
        tag-chip: string,
        in-vocab: bool,
        starred: bool,
    }

    export struct DefLine {
        pos: string,
        text: string,
    }

    export struct VocabRow {
        id: int,
        kind-label: string,
        source: string,
        phonetic: string,
        summary: string,
        source-tag: string,
        in-vocab: bool,
        mastery: int, // 0 new | 1 learning | 2 mastered
        starred: bool,
    }

    export component VocabApp inherits Window {
        title: is-zh ? "生词本 & 收藏" : "Vocabulary & Stars";
        icon: @image-url("../assets/app-mark-48.svg");
        no-frame: true;
        default-font-family: "Microsoft YaHei UI";
        preferred-width: 880px;
        preferred-height: 500px;
        min-width: 740px;
        min-height: 380px;
        background: c-app;

        in-out property <bool> is-dark: false;
        in-out property <bool> is-zh: false;
        in-out property <bool> is-maximized: false;
        in-out property <bool> pinned: false;
        in-out property <bool> right-pane-open: true;
        in-out property <length> right-pane-width: 320px;

        property <color> c-app: is-dark ? #121416 : #f5f7f9;
        property <color> c-surface: is-dark ? #191c1f : #ffffff;
        property <color> c-raised: is-dark ? #202326 : #ffffff;
        property <color> c-sunken: is-dark ? #0d1012 : #f0f3f5;
        property <color> c-hover: is-dark ? #f0f6fc0e : #262f380d;
        property <color> c-line-soft: is-dark ? #f0f6fc0f : #262f3812;
        property <color> c-line: is-dark ? #f0f6fc18 : #262f381c;
        property <color> c-fg: is-dark ? #eaedf0 : #1b2025;
        property <color> c-fg2: is-dark ? #b0b5b9 : #50565c;
        property <color> c-fg3: is-dark ? #808488 : #767b80;
        property <color> c-fg4: is-dark ? #5a5e62 : rgb(158, 162, 166);
        property <color> c-accent: is-dark ? #3fae90 : #00896d;
        property <color> c-accent-soft: is-dark ? #3fae902b : #00896d1f;
        property <color> c-accent-text: is-dark ? rgb(110, 204, 176) : #006c54;
        property <color> c-on-accent: is-dark ? #061a14 : #fcfcfc;
        property <color> c-danger-soft: is-dark ? #e8605b24 : #d33b3617;
        property <color> c-danger-text: is-dark ? #f58b84 : #ba2b28;
        property <color> c-warn-soft: is-dark ? #eba94128 : #df911a24;
        property <color> c-warn-text: is-dark ? #edbf71 : #8d5406;
        property <color> c-warn: is-dark ? #eba941 : #df911a;
        property <color> c-ok-soft: is-dark ? #44b78228 : #2b966720;
        property <color> c-ok-text: is-dark ? #70ca9c : #176e4a;

        in-out property <string> summary-text: "0 vocab · 0 starred";
        in-out property <[string]> scope-labels: ["Vocabulary", "Starred ★", "Words", "Phrases", "Sentences"];
        in-out property <[string]> mastery-filter-labels: ["All status", "New", "Learning", "Mastered"];
        in-out property <[string]> mastery-labels: ["New", "Learning", "Mastered"];
        in-out property <[string]> kind-labels: ["Word", "Phrase", "Sentence"];
        in-out property <int> scope-idx: 0;
        in-out property <int> mastery-filter: 0;
        in-out property <string> search-query: "";
        in-out property <[VocabRow]> rows: [];
        in-out property <int> selected-id: -1;
        in-out property <[string]> scope-counts: ["0", "0", "0", "0", "0"];
        in-out property <string> toast-text: "";

        // Dictionary mode
        in-out property <bool> dict-mode: false;
        in-out property <string> dict-badge: "770k";
        in-out property <string> dict-hit-count: "";
        in-out property <bool> dict-expanded: false;
        in-out property <[DictListRow]> dict-rows: [];
        in-out property <int> dict-sel-idx: -1;
        in-out property <int> dict-extra-count: 0;
        in-out property <bool> online-loading: false;

        // Right-pane reading card
        in-out property <bool> has-sel: false;
        in-out property <bool> editing: false;
        in-out property <bool> det-saved-exists: false;
        in-out property <string> det-source-tag: "";
        in-out property <string> det-bnc: "";
        in-out property <string> det-source: "";
        in-out property <string> det-phonetic: "";
        in-out property <string> det-stars: "";
        in-out property <[string]> det-tags: [];
        in-out property <[DefLine]> det-defs: [];
        in-out property <string> det-en-def: "";
        in-out property <string> det-forms-text: "";
        in-out property <string> det-examples: "";
        in-out property <string> det-translation: "";
        in-out property <string> det-context: "";
        in-out property <string> det-note: "";
        in-out property <bool> det-in-vocab: false;
        in-out property <int> det-mastery: 0;
        in-out property <bool> det-starred: false;

        // Empty-state daily recommendation
        in-out property <string> daily-word: "empirical";
        in-out property <string> daily-phonetic: "";
        in-out property <string> daily-bnc: "";
        in-out property <string> daily-summary: "";
        in-out property <string> daily-en-def: "";

        // Inline add drawer
        in-out property <bool> show-add: false;
        in-out property <int> add-kind: 0;
        in-out property <string> add-source: "";
        in-out property <string> add-trans: "";
        in-out property <string> add-note: "";
        in-out property <bool> add-in-vocab: true;
        in-out property <bool> add-starred: false;

        callback toggle-pin();
        callback toggle-right-pane();
        callback save-pane-state(int, bool);
        callback minimize-window();
        callback toggle-maximize();
        callback close-window();
        callback filter-changed();
        callback search-dict();
        callback select-row(int);
        callback cycle-row-mastery(int);
        callback toggle-row-star(int);
        callback toggle-det-vocab();
        callback toggle-det-star();
        callback set-det-mastery(int);
        callback save-detail();
        callback delete-selected();
        callback copy-selected();
        callback add-submit();
        callback export-csv();
        callback export-md();
        callback dict-mode-changed(bool);
        callback dict-toggle-expand();
        callback dict-select(int);
        callback online-lookup();
        callback open-daily-word();

        Rectangle {
            width: 100%; height: 100%; background: c-app;

            VerticalLayout {
                x: 0px; y: 0px; width: 100%; height: 100%;
                // 32px frameless title bar (NO divider line underneath!)
                Rectangle {
                    height: 32px; background: c-app;
                    HorizontalLayout {
                        Rectangle {
                            horizontal-stretch: 1;
                            HorizontalLayout {
                                padding-left: 12px; spacing: 8px; alignment: start;
                                Image { source: @image-url("../assets/app-mark-16.svg"); width: 16px; height: 16px; y: 8px; }
                                Text { text: is-zh ? "Translate · 生词本 & 收藏" : "Translate · Vocabulary & Stars"; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                            }
                        }
                        // Right word-preview pane toggle (matches panel-right icon)
                        Rectangle {
                            width: 36px; height: 32px;
                            background: right-pane-open ? c-accent-soft : (rp-ta.has-hover ? c-hover : transparent);
                            Image {
                                source: @image-url("../assets/icons/panel-right.svg");
                                width: 13px; height: 13px; x: 11.5px; y: 9.5px;
                                colorize: right-pane-open ? c-accent-text : c-fg3;
                            }
                            rp-ta := TouchArea {
                                mouse-cursor: pointer;
                                clicked => { toggle-right-pane(); }
                            }
                        }
                        // Pin toggle (default unpinned; raises to front on open)
                        Rectangle {
                            width: 36px; height: 32px;
                            background: pinned ? c-accent-soft : (pin-ta.has-hover ? c-hover : transparent);
                            Image {
                                source: @image-url("../assets/icons/pin.svg");
                                width: 13px; height: 13px; x: 11.5px; y: 9.5px;
                                colorize: pinned ? c-accent-text : c-fg3;
                            }
                            pin-ta := TouchArea { mouse-cursor: pointer; clicked => { toggle-pin(); } }
                        }
                        Rectangle {
                            width: 40px; height: 32px;
                            background: min-ta.has-hover ? c-hover : transparent;
                            Image { source: @image-url("../assets/icons/minus.svg"); width: 13px; height: 13px; x: 13.5px; y: 9.5px; colorize: c-fg3; }
                            min-ta := TouchArea { mouse-cursor: pointer; clicked => { minimize-window(); } }
                        }
                        Rectangle {
                            width: 40px; height: 32px;
                            background: max-ta.has-hover ? c-hover : transparent;
                            Image {
                                source: is-maximized
                                    ? @image-url("../assets/icons/restore.svg")
                                    : @image-url("../assets/icons/maximize.svg");
                                width: 12px; height: 12px; x: 14px; y: 10px; colorize: c-fg3;
                            }
                            max-ta := TouchArea { mouse-cursor: pointer; clicked => { toggle-maximize(); } }
                        }
                        Rectangle {
                            width: 44px; height: 32px;
                            background: cls-ta.has-hover ? #db2c2b : transparent;
                            Image { source: @image-url("../assets/icons/x-win.svg"); width: 13px; height: 13px; x: 15.5px; y: 9.5px; colorize: cls-ta.has-hover ? #ffffff : c-fg3; }
                            cls-ta := TouchArea { mouse-cursor: pointer; clicked => { close-window(); } }
                        }
                    }
                }

                HorizontalLayout {
                    vertical-stretch: 1;

                    // Sidebar (compact 176px, middle section scrollable so export buttons never clip)
                    Rectangle {
                        width: 176px; background: c-app;
                        VerticalLayout {
                            padding: 8px; spacing: 6px;
                            VerticalLayout {
                                padding-left: 6px; spacing: 1px;
                                Text { text: is-zh ? "独立词库" : "Vocabulary"; font-size: 13px; font-weight: 600; color: c-fg; }
                                Text { text: summary-text; font-size: 11px; color: c-fg3; }
                            }
                            Rectangle {
                                vertical-stretch: 1;
                                clip: true;
                                side-sv := ScrollView {
                                    width: 100%; height: 100%;
                                    horizontal-scrollbar-policy: always-off;
                                    vertical-scrollbar-policy: as-needed;
                                    VerticalLayout {
                                        width: side-sv.visible-width;
                                        spacing: 6px; alignment: start;
                                        VerticalLayout {
                                            spacing: 1px;
                                            for lbl[i] in scope-labels: Rectangle {
                                                height: 26px; border-radius: 6px;
                                                background: (!dict-mode && scope-idx == i) ? c-surface : (sn.has-hover ? c-hover : transparent);
                                                border-width: (!dict-mode && scope-idx == i) ? 1px : 0px;
                                                border-color: c-line-soft;
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 6px;
                                                    Text { text: lbl; font-size: 12px; color: (!dict-mode && scope-idx == i) ? c-fg : c-fg2; vertical-alignment: center; horizontal-stretch: 1; }
                                                    VerticalLayout {
                                                        alignment: center;
                                                        Rectangle {
                                                            height: 17px; border-radius: 4px; background: c-sunken;
                                                            HorizontalLayout {
                                                                padding-left: 5px; padding-right: 5px;
                                                                Text { text: scope-counts[i]; font-size: 10px; color: c-fg3; vertical-alignment: center; }
                                                            }
                                                        }
                                                    }
                                                }
                                                sn := TouchArea { mouse-cursor: pointer; clicked => { dict-mode = false; scope-idx = i; dict-mode-changed(false); filter-changed(); } }
                                            }
                                        }
                                        Rectangle { height: 1px; background: c-line-soft; }
                                        Rectangle {
                                            height: 28px; border-radius: 6px;
                                            background: dict-mode ? c-surface : (dn-ta.has-hover ? c-hover : transparent);
                                            border-width: dict-mode ? 1px : 0px;
                                            border-color: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 8px; padding-right: 6px;
                                                Text { text: is-zh ? "内置词典" : "Dictionary"; font-size: 12px; font-weight: dict-mode ? 600 : 400; color: dict-mode ? c-accent-text : c-fg2; vertical-alignment: center; horizontal-stretch: 1; }
                                                VerticalLayout {
                                                    alignment: center;
                                                    Rectangle {
                                                        height: 17px; border-radius: 4px; background: dict-mode ? c-accent-soft : c-sunken;
                                                        HorizontalLayout {
                                                            padding-left: 5px; padding-right: 5px;
                                                            Text { text: dict-badge; font-size: 10px; color: dict-mode ? c-accent-text : c-fg3; vertical-alignment: center; }
                                                        }
                                                    }
                                                }
                                            }
                                            dn-ta := TouchArea { mouse-cursor: pointer; clicked => { dict-mode = true; dict-mode-changed(true); } }
                                        }
                                        Rectangle { height: 1px; background: c-line-soft; }
                                        VerticalLayout {
                                            spacing: 2px;
                                            HorizontalLayout {
                                                padding-left: 8px;
                                                Text { text: is-zh ? "掌握度" : "Mastery"; font-size: 11px; font-weight: 500; color: c-fg3; }
                                            }
                                            for ml[i] in mastery-filter-labels: Rectangle {
                                                height: 22px; border-radius: 5px;
                                                background: mastery-filter == i ? c-sunken : (mf.has-hover ? c-hover : transparent);
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 8px;
                                                    Text { text: ml; font-size: 11px; color: mastery-filter == i ? c-fg : c-fg3; vertical-alignment: center; }
                                                }
                                                mf := TouchArea { mouse-cursor: pointer; clicked => { mastery-filter = i; filter-changed(); } }
                                            }
                                        }
                                    }
                                }
                            }
                            Rectangle {
                                background: c-app;
                                VerticalLayout {
                                    padding-top: 2px; spacing: 4px;
                                    Rectangle {
                                        height: 26px; border-radius: 6px; background: c-raised; border-width: 1px; border-color: c-line;
                                        Text { text: is-zh ? "导出 CSV" : "Export CSV"; font-size: 11px; color: c-fg; horizontal-alignment: center; vertical-alignment: center; }
                                        TouchArea { mouse-cursor: pointer; clicked => { export-csv(); } }
                                    }
                                    Rectangle {
                                        height: 26px; border-radius: 6px; background: c-raised; border-width: 1px; border-color: c-line;
                                        Text { text: is-zh ? "导出 Markdown" : "Export Markdown"; font-size: 11px; color: c-fg; horizontal-alignment: center; vertical-alignment: center; }
                                        TouchArea { mouse-cursor: pointer; clicked => { export-md(); } }
                                    }
                                }
                            }
                        }
                    }

                    Rectangle { width: 1px; background: c-line-soft; }

                    // Center list column (stretches cleanly when right pane collapses or resizes)
                    Rectangle {
                        horizontal-stretch: 1;
                        min-width: 240px;
                        clip: true;
                        background: c-app;
                        VerticalLayout {
                            width: 100%; height: 100%;

                            // Unified top search bar with magnifying glass icon on the right
                            HorizontalLayout {
                                padding: 8px; spacing: 6px;
                                Rectangle {
                                    horizontal-stretch: 1; height: 32px; border-radius: 6px;
                                    background: c-surface;
                                    border-width: 1px;
                                    border-color: search-ti.has-focus ? c-accent : c-line;
                                    HorizontalLayout {
                                        padding-left: 10px; padding-right: 4px; spacing: 4px;
                                        Rectangle {
                                            horizontal-stretch: 1; clip: true;
                                            search-ti := TextInput {
                                                width: parent.width; height: parent.height;
                                                text <=> root.search-query;
                                                font-size: 12px; color: c-fg; vertical-alignment: center;
                                                single-line: true;
                                                selection-background-color: c-accent;
                                                selection-foreground-color: c-on-accent;
                                                edited => { filter-changed(); }
                                                accepted => { search-dict(); }
                                            }
                                            if search-query == "" && !search-ti.has-focus: Text {
                                                x: 0px; width: parent.width; height: parent.height;
                                                text: is-zh ? "搜索中英文 / 查词典…" : "Search words / dict…";
                                                font-size: 12px; color: c-fg4; vertical-alignment: center; overflow: elide;
                                            }
                                        }
                                        VerticalLayout {
                                            alignment: center;
                                            Rectangle {
                                                width: 24px; height: 24px; border-radius: 5px;
                                                background: mag-ta.has-hover ? c-hover : transparent;
                                                Image {
                                                    source: @image-url("../assets/icons/search.svg");
                                                    width: 13px; height: 13px; x: 5.5px; y: 5.5px;
                                                    colorize: mag-ta.has-hover ? c-accent-text : c-fg3;
                                                }
                                                mag-ta := TouchArea {
                                                    mouse-cursor: pointer;
                                                    clicked => { search-dict(); }
                                                }
                                            }
                                        }
                                    }
                                }
                                Rectangle {
                                    width: 74px; height: 32px; border-radius: 6px; background: c-accent;
                                    Text { text: is-zh ? "新增条目" : "Add"; font-size: 12px; font-weight: 500; color: c-on-accent; horizontal-alignment: center; vertical-alignment: center; }
                                    TouchArea { mouse-cursor: pointer; clicked => { show-add = !show-add; } }
                                }
                            }

                            // Inline Add form (compact, IME-safe placeholders, Enter saves / Esc closes)
                            if show-add: FocusScope {
                                key-pressed(ev) => {
                                    if ev.text == Key.Escape {
                                        show-add = false;
                                        return accept;
                                    }
                                    reject
                                }
                                Rectangle {
                                    background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 8px; spacing: 5px;
                                        HorizontalLayout {
                                            spacing: 4px;
                                            for kl[i] in kind-labels: Rectangle {
                                                height: 22px; border-radius: 5px; horizontal-stretch: 1;
                                                background: add-kind == i ? c-accent-soft : c-sunken;
                                                Text { text: kl; font-size: 11px; color: add-kind == i ? c-accent-text : c-fg2; horizontal-alignment: center; vertical-alignment: center; }
                                                TouchArea { mouse-cursor: pointer; clicked => { add-kind = i; } }
                                            }
                                        }
                                        Rectangle {
                                            height: 26px; border-radius: 5px; background: c-sunken; clip: true;
                                            add-src-ti := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.add-source; font-size: 12px; color: c-fg; vertical-alignment: center; single-line: true; selection-background-color: c-accent; selection-foreground-color: c-on-accent; accepted => { add-submit(); } }
                                            if add-source == "" && !add-src-ti.has-focus: Text { x: 8px; width: parent.width - 16px; height: parent.height; text: is-zh ? "原文（必填）" : "Source (required)"; font-size: 11px; color: c-fg4; vertical-alignment: center; overflow: elide; }
                                        }
                                        Rectangle {
                                            height: 26px; border-radius: 5px; background: c-sunken; clip: true;
                                            add-tr-ti := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.add-trans; font-size: 12px; color: c-fg; vertical-alignment: center; single-line: true; selection-background-color: c-accent; selection-foreground-color: c-on-accent; accepted => { add-submit(); } }
                                            if add-trans == "" && !add-tr-ti.has-focus: Text { x: 8px; width: parent.width - 16px; height: parent.height; text: is-zh ? "译文 / 释义（可留空自动查词典）" : "Translation (auto-filled if blank)"; font-size: 11px; color: c-fg4; vertical-alignment: center; overflow: elide; }
                                        }
                                        Rectangle {
                                            height: 26px; border-radius: 5px; background: c-sunken; clip: true;
                                            add-nt-ti := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.add-note; font-size: 12px; color: c-fg; vertical-alignment: center; single-line: true; selection-background-color: c-accent; selection-foreground-color: c-on-accent; accepted => { add-submit(); } }
                                            if add-note == "" && !add-nt-ti.has-focus: Text { x: 8px; width: parent.width - 16px; height: parent.height; text: is-zh ? "备注（可选）" : "Note (optional)"; font-size: 11px; color: c-fg4; vertical-alignment: center; overflow: elide; }
                                        }
                                        HorizontalLayout {
                                            spacing: 6px; alignment: space-between;
                                            HorizontalLayout {
                                                spacing: 4px;
                                                Rectangle {
                                                    height: 22px; border-radius: 5px; background: add-in-vocab ? c-accent-soft : c-sunken;
                                                    HorizontalLayout { padding-left: 7px; padding-right: 7px; Text { text: add-in-vocab ? (is-zh ? "✓ 生词本" : "✓ Vocab") : (is-zh ? "生词本" : "Vocab"); font-size: 11px; color: add-in-vocab ? c-accent-text : c-fg3; vertical-alignment: center; } }
                                                    TouchArea { mouse-cursor: pointer; clicked => { add-in-vocab = !add-in-vocab; } }
                                                }
                                                Rectangle {
                                                    height: 22px; border-radius: 5px; background: add-starred ? c-warn-soft : c-sunken;
                                                    HorizontalLayout { padding-left: 7px; padding-right: 7px; Text { text: add-starred ? (is-zh ? "★ 收藏" : "★ Star") : (is-zh ? "☆ 收藏" : "☆ Star"); font-size: 11px; color: add-starred ? c-warn-text : c-fg3; vertical-alignment: center; } }
                                                    TouchArea { mouse-cursor: pointer; clicked => { add-starred = !add-starred; } }
                                                }
                                            }
                                            HorizontalLayout {
                                                spacing: 4px;
                                                Rectangle {
                                                    height: 22px; border-radius: 5px; background: c-sunken;
                                                    HorizontalLayout { padding-left: 8px; padding-right: 8px; Text { text: is-zh ? "取消" : "Cancel"; font-size: 11px; color: c-fg2; vertical-alignment: center; } }
                                                    TouchArea { mouse-cursor: pointer; clicked => { show-add = false; } }
                                                }
                                                Rectangle {
                                                    height: 22px; border-radius: 5px; background: c-accent;
                                                    HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "保存" : "Save"; font-size: 11px; color: c-on-accent; vertical-alignment: center; } }
                                                    TouchArea { mouse-cursor: pointer; clicked => { add-submit(); } }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Compact scope hint bar
                            Rectangle {
                                height: 24px; background: c-sunken; clip: true;
                                HorizontalLayout {
                                    padding-left: 10px; padding-right: 8px; spacing: 6px; alignment: space-between;
                                    Text {
                                        text: dict-mode
                                            ? (is-zh ? "1 词 = 1 条核心匹配" : "1 word = 1 core entry")
                                            : (is-zh ? "● 生词 · ★ 收藏" : "● Vocab · ★ Star");
                                        font-size: 11px; color: c-fg3; vertical-alignment: center; overflow: elide;
                                        horizontal-stretch: 1;
                                    }
                                    if dict-mode && search-query != "": Rectangle {
                                        height: 18px; border-radius: 4px;
                                        background: online-ta.has-hover ? c-accent-soft : c-surface;
                                        border-width: 1px; border-color: online-loading ? c-accent : c-line;
                                        HorizontalLayout {
                                            padding-left: 6px; padding-right: 6px;
                                            Text {
                                                text: online-loading
                                                    ? (is-zh ? "查询中…" : "Searching…")
                                                    : (is-zh ? "在线查词" : "Online");
                                                font-size: 10px; font-weight: 500;
                                                color: c-accent-text; vertical-alignment: center;
                                            }
                                        }
                                        online-ta := TouchArea {
                                            mouse-cursor: pointer;
                                            enabled: !online-loading;
                                            clicked => { online-lookup(); }
                                        }
                                    }
                                    Text {
                                        text: dict-hit-count;
                                        font-size: 11px; color: c-fg4; vertical-alignment: center;
                                    }
                                }
                            }
                            Rectangle { height: 1px; background: c-line-soft; }

                            // Dictionary Mode List (primary entry + collapsible related phrases/forms)
                            if dict-mode: Rectangle {
                                vertical-stretch: 1;
                                clip: true;
                                dict-sv := ScrollView {
                                    width: 100%; height: 100%;
                                    horizontal-scrollbar-policy: always-off;
                                    VerticalLayout {
                                        width: dict-sv.visible-width;
                                        padding: 8px; spacing: 4px; alignment: start;
                                        if dict-rows.length == 0: VerticalLayout {
                                            spacing: 8px; padding-top: 12px; alignment: start;
                                            Rectangle {
                                                border-radius: 8px; background: c-surface; border-width: 1px; border-color: c-line-soft;
                                                VerticalLayout {
                                                    padding: 12px; spacing: 6px;
                                                    Text { text: is-zh ? "未找到匹配词条" : "No matching dictionary entry"; font-size: 12px; font-weight: 600; color: c-fg2; }
                                                    Text {
                                                        text: online-loading
                                                            ? (is-zh ? "正在联网查询…" : "Searching online…")
                                                            : (is-zh ? "离线词库未收录" : "Not in offline dictionary");
                                                        font-size: 11px; color: c-fg3; wrap: word-wrap;
                                                    }
                                                    HorizontalLayout {
                                                        spacing: 6px; alignment: start;
                                                        Rectangle {
                                                            height: 24px; border-radius: 5px; background: c-accent;
                                                            HorizontalLayout { padding-left: 9px; padding-right: 9px; Text { text: online-loading ? (is-zh ? "查询中…" : "Searching…") : (is-zh ? "在线查词" : "Online lookup"); font-size: 11px; font-weight: 500; color: c-on-accent; vertical-alignment: center; } }
                                                            TouchArea { mouse-cursor: pointer; enabled: !online-loading; clicked => { online-lookup(); } }
                                                        }
                                                        Rectangle {
                                                            height: 24px; border-radius: 5px; background: c-sunken; border-width: 1px; border-color: c-line-soft;
                                                            HorizontalLayout { padding-left: 8px; padding-right: 8px; Text { text: is-zh ? "清空搜索" : "Clear search"; font-size: 11px; color: c-fg2; vertical-alignment: center; } }
                                                            TouchArea { mouse-cursor: pointer; clicked => { search-query = ""; search-dict(); } }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        for dr[di] in dict-rows: VerticalLayout {
                                            spacing: 4px;
                                            if di == 0 || dict-expanded || search-query == "": Rectangle {
                                                border-radius: 7px;
                                                background: di == dict-sel-idx ? c-surface : (drt.has-hover ? c-hover : transparent);
                                                border-width: di == dict-sel-idx ? 1px : 0px;
                                                border-color: c-line;
                                                drt := TouchArea { mouse-cursor: pointer; clicked => { dict-select(di); } }
                                                HorizontalLayout {
                                                    padding: 8px; spacing: 6px;
                                                    VerticalLayout {
                                                        horizontal-stretch: 1; spacing: 2px;
                                                        HorizontalLayout {
                                                            spacing: 6px; alignment: start;
                                                            Text { text: dr.word; font-size: 13px; font-weight: di == 0 ? 600 : 500; color: c-fg; overflow: elide; vertical-alignment: center; }
                                                            if dr.phonetic != "": Text { text: dr.phonetic; font-size: 11px; color: c-fg3; overflow: elide; vertical-alignment: center; }
                                                            if dr.tag-chip != "": VerticalLayout {
                                                                alignment: center;
                                                                Rectangle {
                                                                    height: 16px; border-radius: 4px; background: c-sunken;
                                                                    HorizontalLayout { padding-left: 4px; padding-right: 4px; Text { text: dr.tag-chip; font-size: 10px; color: c-fg3; vertical-alignment: center; } }
                                                                }
                                                            }
                                                        }
                                                        Text { text: dr.summary; font-size: 11px; color: c-fg2; overflow: elide; }
                                                    }
                                                    HorizontalLayout {
                                                        spacing: 3px; alignment: center;
                                                        if dr.in-vocab: VerticalLayout {
                                                            alignment: center;
                                                            Rectangle {
                                                                height: 17px; border-radius: 4px; background: c-accent-soft;
                                                                HorizontalLayout { padding-left: 5px; padding-right: 5px; Text { text: is-zh ? "已存" : "Saved"; font-size: 10px; color: c-accent-text; vertical-alignment: center; } }
                                                            }
                                                        }
                                                        Text { text: dr.starred ? "★" : ""; font-size: 12px; color: c-warn; vertical-alignment: center; }
                                                    }
                                                }
                                            }
                                            if di == 0 && search-query != "" && dict-extra-count > 0: Rectangle {
                                                height: 26px; border-radius: 5px;
                                                background: exp-ta.has-hover ? c-hover : transparent;
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 8px; alignment: space-between;
                                                    Text {
                                                        text: dict-expanded
                                                            ? (is-zh ? "收起相关短语与变形" : "Hide related phrases & forms")
                                                            : (is-zh ? "展开更多相关短语与变形（" + dict-extra-count + " 条）" : "Show " + dict-extra-count + " related phrases & forms");
                                                        font-size: 11px; color: c-fg3; vertical-alignment: center; overflow: elide; horizontal-stretch: 1;
                                                    }
                                                    Text { text: dict-expanded ? "▴" : "▾"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                                }
                                                exp-ta := TouchArea { mouse-cursor: pointer; clicked => { dict-toggle-expand(); } }
                                            }
                                        }
                                    }
                                }
                            }

                            // Personal Vocab Mode List
                            if !dict-mode: Rectangle {
                                vertical-stretch: 1;
                                clip: true;
                                vocab-sv := ScrollView {
                                    width: 100%; height: 100%;
                                    horizontal-scrollbar-policy: always-off;
                                    VerticalLayout {
                                        width: vocab-sv.visible-width;
                                        padding: 8px; spacing: 3px; alignment: start;
                                        if rows.length == 0: VerticalLayout {
                                            spacing: 8px; padding-top: 6px; alignment: start;
                                            Rectangle {
                                                border-radius: 8px; background: c-surface; border-width: 1px; border-color: c-line-soft;
                                                VerticalLayout {
                                                    padding: 12px; spacing: 8px;
                                                    Text { text: is-zh ? "词库还没有记录" : "Your library is empty"; font-size: 12px; font-weight: 600; color: c-fg2; }
                                                    HorizontalLayout {
                                                        spacing: 5px; alignment: start;
                                                        for sw in ["university", "empirical", "paradigm"]: Rectangle {
                                                            height: 24px; border-radius: 5px; background: c-sunken; border-width: 1px; border-color: c-line-soft;
                                                            HorizontalLayout { padding-left: 7px; padding-right: 7px; Text { text: sw; font-size: 11px; color: c-fg2; vertical-alignment: center; } }
                                                            TouchArea { mouse-cursor: pointer; clicked => { search-query = sw; search-dict(); } }
                                                        }
                                                    }
                                                    HorizontalLayout {
                                                        spacing: 6px; alignment: start;
                                                        Rectangle {
                                                            height: 26px; border-radius: 6px; background: c-accent-soft;
                                                            HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "浏览内置词典" : "Browse dictionary"; font-size: 11px; font-weight: 500; color: c-accent-text; vertical-alignment: center; } }
                                                            TouchArea { mouse-cursor: pointer; clicked => { search-dict(); } }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        for row in rows: Rectangle {
                                            border-radius: 7px;
                                            background: row.id == selected-id ? c-surface : (rt.has-hover ? c-hover : transparent);
                                            border-width: row.id == selected-id ? 1px : 0px;
                                            border-color: c-line;
                                            rt := TouchArea { mouse-cursor: pointer; clicked => { select-row(row.id); } }
                                            HorizontalLayout {
                                                padding: 8px; spacing: 6px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    HorizontalLayout {
                                                        spacing: 5px; alignment: start;
                                                        Text { text: row.source; font-size: 13px; font-weight: 500; color: c-fg; overflow: elide; vertical-alignment: center; }
                                                        if row.phonetic != "": Text { text: row.phonetic; font-size: 11px; color: c-fg3; overflow: elide; vertical-alignment: center; }
                                                    }
                                                    Text { text: row.summary; font-size: 11px; color: c-fg2; overflow: elide; }
                                                }
                                                HorizontalLayout {
                                                    spacing: 3px; alignment: center;
                                                    if row.in-vocab: VerticalLayout {
                                                        alignment: center;
                                                        Rectangle {
                                                            height: 18px; border-radius: 4px;
                                                            background: row.mastery == 2 ? c-ok-soft : (row.mastery == 1 ? c-warn-soft : c-danger-soft);
                                                            HorizontalLayout {
                                                                padding-left: 5px; padding-right: 5px;
                                                                Text {
                                                                    text: row.mastery == 2 ? (is-zh ? "已掌握" : "Mastered") : (row.mastery == 1 ? (is-zh ? "模糊" : "Learning") : (is-zh ? "未掌握" : "New"));
                                                                    font-size: 10px; font-weight: 500;
                                                                    color: row.mastery == 2 ? c-ok-text : (row.mastery == 1 ? c-warn-text : c-danger-text);
                                                                    vertical-alignment: center;
                                                                }
                                                            }
                                                            TouchArea { mouse-cursor: pointer; clicked => { cycle-row-mastery(row.id); } }
                                                        }
                                                    }
                                                    VerticalLayout {
                                                        alignment: center;
                                                        Rectangle {
                                                            width: 22px; height: 22px; border-radius: 5px;
                                                            Text { text: row.starred ? "★" : "☆"; font-size: 13px; color: row.starred ? c-warn : c-fg4; horizontal-alignment: center; vertical-alignment: center; }
                                                            TouchArea { mouse-cursor: pointer; clicked => { toggle-row-star(row.id); } }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Draggable vertical splitter between center list and right word preview
                    if right-pane-open: Rectangle {
                        width: 7px;
                        background: transparent;
                        Rectangle {
                            x: split-ta.pressed || split-ta.has-hover ? 2px : 3px;
                            width: split-ta.pressed || split-ta.has-hover ? 3px : 1px;
                            height: 100%;
                            border-radius: split-ta.pressed || split-ta.has-hover ? 1.5px : 0px;
                            background: split-ta.pressed || split-ta.has-hover ? c-accent : c-line-soft;
                        }
                        split-ta := TouchArea {
                            mouse-cursor: col-resize;
                            moved => {
                                if self.pressed {
                                    let max-w = max(220px, root.width - 424px);
                                    root.right-pane-width = clamp(
                                        root.right-pane-width - (self.mouse-x - self.pressed-x),
                                        220px,
                                        max-w
                                    );
                                }
                            }
                            pointer-event(ev) => {
                                if ev.kind == PointerEventKind.up || ev.kind == PointerEventKind.cancel {
                                    root.save-pane-state(Math.round(root.right-pane-width / 1px), root.right-pane-open);
                                }
                            }
                        }
                    }

                    // Right Pane: Resizable & Collapsible Word Showcase Card
                    if right-pane-open: Rectangle {
                        width: clamp(root.right-pane-width, 220px, max(220px, root.width - 424px));
                        clip: true;
                        background: c-surface;

                        // Empty State: Daily High-Frequency Word + Quick Tips (never blank white!)
                        if !has-sel: Rectangle {
                            width: 100%; height: 100%; clip: true;
                            empty-sv := ScrollView {
                                width: 100%; height: 100%;
                                horizontal-scrollbar-policy: always-off;
                                VerticalLayout {
                                    width: empty-sv.visible-width;
                                    padding: 16px; spacing: 10px; alignment: start;
                                Rectangle {
                                    border-radius: 10px; background: c-app; border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 6px;
                                        HorizontalLayout {
                                            alignment: space-between;
                                            Rectangle {
                                                height: 18px; border-radius: 4px; background: c-accent-soft;
                                                HorizontalLayout { padding-left: 6px; padding-right: 6px; Text { text: is-zh ? "每日高频推荐" : "Word of the day"; font-size: 10px; font-weight: 500; color: c-accent-text; vertical-alignment: center; } }
                                            }
                                            Text { text: daily-bnc; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                        }
                                        HorizontalLayout {
                                            spacing: 8px; alignment: start;
                                            Text { text: daily-word; font-size: 17px; font-weight: 700; color: c-fg; vertical-alignment: center; }
                                            if daily-phonetic != "": Text { text: daily-phonetic; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                        }
                                        Text { text: daily-summary; font-size: 12px; color: c-fg; wrap: word-wrap; }
                                        if daily-en-def != "": Text { text: daily-en-def; font-size: 11px; color: c-fg3; wrap: word-wrap; }
                                        HorizontalLayout {
                                            alignment: start; padding-top: 2px;
                                            Rectangle {
                                                height: 26px; border-radius: 6px; background: c-accent;
                                                HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "查看详情" : "View entry"; font-size: 11px; font-weight: 500; color: c-on-accent; vertical-alignment: center; } }
                                                TouchArea { mouse-cursor: pointer; clicked => { open-daily-word(); } }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        }

                        // Compact Dictionary Reading Card + Below Actions
                        if has-sel: det-sv := ScrollView {
                            width: 100%; height: 100%;
                            horizontal-scrollbar-policy: always-off;
                            VerticalLayout {
                                width: det-sv.visible-width;
                                padding: 14px; spacing: 10px; alignment: start;

                                // Meta + Headword + Stars + Phonetic + Scroll-safe Exam Tags
                                VerticalLayout {
                                    spacing: 4px;
                                    HorizontalLayout {
                                        alignment: space-between; spacing: 6px;
                                        Text { text: det-source-tag; font-size: 11px; color: c-fg3; vertical-alignment: center; overflow: elide; horizontal-stretch: 1; }
                                        if det-bnc != "": Text { text: det-bnc; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                    }
                                    HorizontalLayout {
                                        alignment: space-between; spacing: 6px;
                                        Text { text: det-source; font-size: 18px; font-weight: 700; color: c-fg; overflow: elide; horizontal-stretch: 1; vertical-alignment: center; }
                                        if det-stars != "": Text { text: det-stars; font-size: 11px; color: c-warn; vertical-alignment: center; }
                                    }
                                    if det-phonetic != "": Text { text: det-phonetic; font-size: 11px; color: c-fg3; wrap: word-wrap; }
                                    if det-tags.length > 0: Rectangle {
                                        height: 22px; clip: true;
                                        tags-sv := ScrollView {
                                            width: 100%; height: 100%;
                                            vertical-scrollbar-policy: always-off;
                                            horizontal-scrollbar-policy: as-needed;
                                            HorizontalLayout {
                                                spacing: 4px; alignment: start;
                                                for tg in det-tags: VerticalLayout {
                                                    alignment: center;
                                                    Rectangle {
                                                        height: 18px; border-radius: 4px; background: c-sunken;
                                                        HorizontalLayout { padding-left: 5px; padding-right: 5px; Text { text: tg; font-size: 10px; color: c-fg3; vertical-alignment: center; } }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                Rectangle { height: 1px; background: c-line-soft; }

                                // Reading View
                                if !editing: VerticalLayout {
                                    spacing: 8px;

                                    // POS-grouped definitions
                                    VerticalLayout {
                                        spacing: 4px;
                                        for df in det-defs: HorizontalLayout {
                                            spacing: 6px; alignment: start;
                                            if df.pos != "": VerticalLayout {
                                                alignment: start;
                                                Rectangle {
                                                    height: 18px; border-radius: 4px; background: c-accent-soft;
                                                    HorizontalLayout { padding-left: 5px; padding-right: 5px; Text { text: df.pos; font-size: 11px; font-weight: 600; color: c-accent-text; vertical-alignment: center; } }
                                                }
                                            }
                                            Text { horizontal-stretch: 1; text: df.text; font-size: 12px; color: c-fg; wrap: word-wrap; }
                                        }
                                    }

                                    // English definition box
                                    if det-en-def != "": Rectangle {
                                        border-radius: 6px; background: c-app; border-width: 1px; border-color: c-line-soft;
                                        VerticalLayout {
                                            padding: 8px;
                                            Text { text: "EN  " + det-en-def; font-size: 11px; color: c-fg2; wrap: word-wrap; }
                                        }
                                    }

                                    // Word forms / exchange (word-wrapped so long verb forms never widen the pane!)
                                    if det-forms-text != "": Rectangle {
                                        border-radius: 5px; background: c-sunken;
                                        VerticalLayout {
                                            padding-left: 7px; padding-right: 7px; padding-top: 5px; padding-bottom: 5px;
                                            Text { text: det-forms-text; font-size: 11px; color: c-fg2; wrap: word-wrap; }
                                        }
                                    }

                                    // Examples / saved context
                                    if det-examples != "" || det-context != "": VerticalLayout {
                                        spacing: 4px;
                                        Text { text: is-zh ? "例句 / 上下文" : "Examples / Context"; font-size: 11px; font-weight: 500; color: c-fg3; }
                                        Rectangle {
                                            border-radius: 5px; background: c-app;
                                            HorizontalLayout {
                                                Rectangle { width: 3px; background: c-accent; }
                                                VerticalLayout {
                                                    padding-left: 8px; padding-right: 8px; padding-top: 6px; padding-bottom: 6px;
                                                    Text { text: det-examples != "" ? det-examples : det-context; font-size: 11px; color: c-fg2; wrap: word-wrap; }
                                                }
                                            }
                                        }
                                    }

                                    Rectangle { height: 1px; background: c-line-soft; }

                                    // Below Reading Card: Actions + Mastery + Note summary
                                    HorizontalLayout {
                                        spacing: 6px;
                                        Rectangle {
                                            horizontal-stretch: 1; height: 30px; border-radius: 6px;
                                            background: det-in-vocab ? c-accent-soft : c-accent;
                                            Text {
                                                text: det-in-vocab ? (is-zh ? "✓ 已在生词本" : "✓ In vocab") : (is-zh ? "加入生词本" : "Add to vocab");
                                                font-size: 12px; font-weight: 500;
                                                color: det-in-vocab ? c-accent-text : c-on-accent;
                                                horizontal-alignment: center; vertical-alignment: center;
                                            }
                                            TouchArea { mouse-cursor: pointer; clicked => { toggle-det-vocab(); } }
                                        }
                                        Rectangle {
                                            height: 30px; border-radius: 6px;
                                            background: det-starred ? c-warn-soft : c-sunken;
                                            border-width: 1px; border-color: det-starred ? transparent : c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 10px; padding-right: 10px;
                                                Text {
                                                    text: det-starred ? (is-zh ? "★ 已收藏" : "★ Starred") : (is-zh ? "☆ 收藏" : "☆ Star");
                                                    font-size: 12px; font-weight: 500;
                                                    color: det-starred ? c-warn-text : c-fg2;
                                                    vertical-alignment: center;
                                                }
                                            }
                                            TouchArea { mouse-cursor: pointer; clicked => { toggle-det-star(); } }
                                        }
                                        Rectangle {
                                            height: 30px; border-radius: 6px; background: c-raised; border-width: 1px; border-color: c-line;
                                            HorizontalLayout { padding-left: 9px; padding-right: 9px; Text { text: is-zh ? "复制" : "Copy"; font-size: 12px; color: c-fg; vertical-alignment: center; } }
                                            TouchArea { mouse-cursor: pointer; clicked => { copy-selected(); } }
                                        }
                                    }

                                    if det-in-vocab: HorizontalLayout {
                                        spacing: 4px;
                                        for ml[i] in mastery-labels: Rectangle {
                                            horizontal-stretch: 1; height: 24px; border-radius: 5px;
                                            background: det-mastery == i ? (i == 2 ? c-ok-soft : (i == 1 ? c-warn-soft : c-danger-soft)) : c-sunken;
                                            Text {
                                                text: ml; font-size: 11px; font-weight: 500;
                                                color: det-mastery == i ? (i == 2 ? c-ok-text : (i == 1 ? c-warn-text : c-danger-text)) : c-fg3;
                                                horizontal-alignment: center; vertical-alignment: center;
                                            }
                                            TouchArea { mouse-cursor: pointer; clicked => { set-det-mastery(i); } }
                                        }
                                    }

                                    VerticalLayout {
                                        spacing: 3px;
                                        HorizontalLayout {
                                            alignment: space-between;
                                            Text { text: is-zh ? "个人备注" : "Note"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                            HorizontalLayout {
                                                spacing: 8px;
                                                if det-saved-exists && !dict-mode: Text {
                                                    text: is-zh ? "删除" : "Delete";
                                                    font-size: 11px; color: c-danger-text; vertical-alignment: center;
                                                    TouchArea { mouse-cursor: pointer; clicked => { delete-selected(); } }
                                                }
                                                Text {
                                                    text: is-zh ? "编辑" : "Edit";
                                                    font-size: 11px; color: c-accent-text; vertical-alignment: center;
                                                    TouchArea { mouse-cursor: pointer; clicked => { editing = true; } }
                                                }
                                            }
                                        }
                                        Rectangle {
                                            border-radius: 6px; background: c-app; border-width: 1px; border-color: c-line-soft;
                                            VerticalLayout {
                                                padding-left: 8px; padding-right: 8px; padding-top: 6px; padding-bottom: 6px;
                                                Text {
                                                    text: det-note != "" ? det-note : (is-zh ? "暂无备注" : "No notes yet");
                                                    font-size: 11px; color: det-note != "" ? c-fg : c-fg4; wrap: word-wrap;
                                                }
                                            }
                                        }
                                    }
                                }

                                // Edit Mode (Text-sizer mirrors keep CJK/ASCII wrapped heights exact & clipped)
                                if editing: VerticalLayout {
                                    spacing: 8px;
                                    VerticalLayout {
                                        spacing: 3px;
                                        Text { text: is-zh ? "译文 / 释义" : "Translation / definition"; font-size: 11px; color: c-fg3; }
                                        Rectangle {
                                            height: max(54px, ed-tr-sz.preferred-height + 20px);
                                            border-radius: 6px; background: c-sunken; clip: true;
                                            ed-tr-sz := Text { x: 8px; y: 8px; width: parent.width - 16px; text: root.det-translation + (root.det-translation == "" ? "" : " "); font-size: 12px; wrap: word-wrap; visible: false; }
                                            TextInput { x: 8px; y: 8px; width: parent.width - 16px; height: parent.height - 16px; text <=> root.det-translation; font-size: 12px; color: c-fg; wrap: word-wrap; single-line: false; selection-background-color: c-accent; selection-foreground-color: c-on-accent; }
                                        }
                                    }
                                    VerticalLayout {
                                        spacing: 3px;
                                        Text { text: is-zh ? "上下文例句" : "Context / examples"; font-size: 11px; color: c-fg3; }
                                        Rectangle {
                                            height: max(46px, ed-ctx-sz.preferred-height + 20px);
                                            border-radius: 6px; background: c-sunken; clip: true;
                                            ed-ctx-sz := Text { x: 8px; y: 8px; width: parent.width - 16px; text: root.det-context + (root.det-context == "" ? "" : " "); font-size: 12px; wrap: word-wrap; visible: false; }
                                            TextInput { x: 8px; y: 8px; width: parent.width - 16px; height: parent.height - 16px; text <=> root.det-context; font-size: 12px; color: c-fg2; wrap: word-wrap; single-line: false; selection-background-color: c-accent; selection-foreground-color: c-on-accent; }
                                        }
                                    }
                                    VerticalLayout {
                                        spacing: 3px;
                                        Text { text: is-zh ? "个人备注" : "Note"; font-size: 11px; color: c-fg3; }
                                        Rectangle {
                                            height: max(54px, ed-nt-sz.preferred-height + 20px);
                                            border-radius: 6px; background: c-sunken; clip: true;
                                            ed-nt-sz := Text { x: 8px; y: 8px; width: parent.width - 16px; text: root.det-note + (root.det-note == "" ? "" : " "); font-size: 12px; wrap: word-wrap; visible: false; }
                                            TextInput { x: 8px; y: 8px; width: parent.width - 16px; height: parent.height - 16px; text <=> root.det-note; font-size: 12px; color: c-fg; wrap: word-wrap; single-line: false; selection-background-color: c-accent; selection-foreground-color: c-on-accent; }
                                        }
                                    }
                                    HorizontalLayout {
                                        alignment: end; spacing: 6px;
                                        Rectangle {
                                            height: 26px; border-radius: 6px; background: c-sunken;
                                            HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "取消" : "Cancel"; font-size: 12px; color: c-fg2; vertical-alignment: center; } }
                                            TouchArea { mouse-cursor: pointer; clicked => { editing = false; } }
                                        }
                                        Rectangle {
                                            height: 26px; border-radius: 6px; background: c-accent;
                                            HorizontalLayout { padding-left: 12px; padding-right: 12px; Text { text: is-zh ? "保存修改" : "Save"; font-size: 12px; color: c-on-accent; vertical-alignment: center; } }
                                            TouchArea { mouse-cursor: pointer; clicked => { save-detail(); } }
                                        }
                                    }
                                }

                                if toast-text != "": Text { text: toast-text; font-size: 11px; color: c-accent-text; }
                            }
                        }
                    }
                }
            }

            Rectangle {
                width: 100%; height: 100%;
                border-width: is-maximized ? 0px : 1px; border-color: c-line; background: transparent;
            }
        }
    }
}

fn kind_label(k: &str, zh: bool) -> &'static str {
    if zh {
        match k {
            "phrase" => "短语",
            "sentence" => "例句",
            _ => "单词",
        }
    } else {
        match k {
            "phrase" => "Phrase",
            "sentence" => "Sentence",
            _ => "Word",
        }
    }
}

fn stars_str(collins: i64) -> String {
    let n = collins.clamp(0, 5) as usize;
    if n == 0 {
        return String::new();
    }
    "★".repeat(n) + &"☆".repeat(5 - n)
}

fn fmt_phonetic(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with('/') || t.starts_with('[') || t.starts_with("US") || t.starts_with("UK") {
        t.to_string()
    } else {
        format!("/{t}/")
    }
}

fn apply_lang(ui: &VocabApp, st: &mut VocabState, zh: bool) {
    if st.zh != zh {
        ui.set_toast_text("".into());
    }
    st.zh = zh;
    ui.set_is_zh(zh);
    let scopes = if zh {
        vec!["生词本", "我的收藏 ★", "单词", "短语", "例句"]
    } else {
        vec!["Vocabulary", "Starred ★", "Words", "Phrases", "Sentences"]
    };
    ui.set_scope_labels(ModelRc::from(Rc::new(VecModel::from(
        scopes.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
    let mf = if zh {
        vec!["全部状态", "未掌握", "模糊", "已掌握"]
    } else {
        vec!["All status", "New", "Learning", "Mastered"]
    };
    ui.set_mastery_filter_labels(ModelRc::from(Rc::new(VecModel::from(
        mf.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
    let ms = if zh {
        vec!["未掌握", "模糊", "已掌握"]
    } else {
        vec!["New", "Learning", "Mastered"]
    };
    ui.set_mastery_labels(ModelRc::from(Rc::new(VecModel::from(
        ms.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
    let kinds = if zh {
        vec!["单词", "短语", "例句"]
    } else {
        vec!["Word", "Phrase", "Sentence"]
    };
    ui.set_kind_labels(ModelRc::from(Rc::new(VecModel::from(
        kinds.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
}

fn mastery_to_i32(m: &str) -> i32 {
    match m {
        "learning" => 1,
        "mastered" => 2,
        _ => 0,
    }
}

fn i32_to_mastery(i: i32) -> &'static str {
    match i {
        1 => "learning",
        2 => "mastered",
        _ => "new",
    }
}

struct VocabState {
    zh: bool,
    pinned: bool,
    db: VocabDb,
    dict: LocalDict,
    dict_hits: Vec<RichDictEntry>,
    dict_sel_idx: Option<usize>,
    online_query: String,
    online_seq: u64,
    online_hits: Vec<RichDictEntry>,
    online_examples: HashMap<String, String>,
    auto_online_attempted: String,
    debounce_gen: u64,
    entries: Vec<VocabEntry>,
    selected_id: Option<i64>,
}

fn send_host(v: Value) {
    if let Ok(mut s) = serde_json::to_string(&v) {
        s.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(s.as_bytes()).and_then(|_| out.flush());
    }
}

fn trigger_online_lookup(ui: &VocabApp, st: &mut VocabState, q: &str) {
    let q = q.trim();
    if q.is_empty() {
        return;
    }
    st.online_seq += 1;
    st.online_query = q.to_string();
    st.auto_online_attempted = q.to_string();
    st.online_hits.clear();
    st.online_examples.clear();
    let seq = st.online_seq;
    ui.set_dict_mode(true);
    ui.set_online_loading(true);
    send_host(json!({"type": "onlineLookup", "query": q, "seq": seq}));
}

fn should_auto_lookup(q: &str) -> bool {
    let t = q.trim();
    if t.is_empty() {
        return false;
    }
    translate_shared::dict::contains_cjk(t) || t.chars().count() >= 2
}

fn update_stats(ui: &VocabApp, st: &VocabState) {
    if let Ok(stats) = st.db.stats() {
        let sum = if st.zh {
            format!("{} 个生词 · {} 条收藏", stats.in_vocab, stats.starred)
        } else {
            format!("{} vocab · {} starred", stats.in_vocab, stats.starred)
        };
        ui.set_summary_text(sum.into());
        ui.set_scope_counts(ModelRc::from(Rc::new(VecModel::from(vec![
            stats.in_vocab.to_string().into(),
            stats.starred.to_string().into(),
            stats.words.to_string().into(),
            stats.phrases.to_string().into(),
            stats.sentences.to_string().into(),
        ]))));
    }
}

fn apply_detail_view(
    ui: &VocabApp,
    zh: bool,
    word: &str,
    phonetic: &str,
    source_tag: &str,
    bnc: i64,
    collins: i64,
    tags_raw: &str,
    oxford: bool,
    translation: &str,
    english_def: &str,
    exchange: &str,
    examples: &str,
    context: &str,
    note: &str,
    saved_exists: bool,
    in_vocab: bool,
    mastery: &str,
    starred: bool,
) {
    ui.set_has_sel(true);
    ui.set_det_saved_exists(saved_exists);
    ui.set_det_source(word.into());
    ui.set_det_phonetic(fmt_phonetic(phonetic).into());
    ui.set_det_source_tag(source_tag.into());
    ui.set_det_bnc(if bnc > 0 { format!("BNC #{bnc}") } else { String::new() }.into());
    ui.set_det_stars(stars_str(collins).into());

    let has_ox = oxford || tags_raw.split_whitespace().any(|t| t.eq_ignore_ascii_case("oxford"));
    let tag_vec: Vec<slint::SharedString> = format_tags(tags_raw, has_ox, zh)
        .into_iter()
        .take(6)
        .map(Into::into)
        .collect();
    ui.set_det_tags(ModelRc::from(Rc::new(VecModel::from(tag_vec))));

    let defs: Vec<DefLine> = split_pos_lines(translation)
        .into_iter()
        .map(|(p, t)| DefLine { pos: p.into(), text: t.into() })
        .collect();
    ui.set_det_defs(ModelRc::from(Rc::new(VecModel::from(defs))));

    let en_short = english_def
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join("\n");
    ui.set_det_en_def(en_short.into());

    let forms = parse_exchange(exchange, zh);
    let forms_text = if forms.is_empty() {
        String::new()
    } else {
        let joined = forms
            .into_iter()
            .take(6)
            .map(|(l, v)| format!("{l} {v}"))
            .collect::<Vec<_>>()
            .join(" · ");
        if zh {
            format!("词形：{joined}")
        } else {
            format!("Forms: {joined}")
        }
    };
    ui.set_det_forms_text(forms_text.into());

    ui.set_det_examples(examples.into());
    ui.set_det_translation(translation.into());
    ui.set_det_context(context.into());
    ui.set_det_note(note.into());
    ui.set_det_in_vocab(in_vocab);
    ui.set_det_mastery(mastery_to_i32(mastery));
    ui.set_det_starred(starred);
}

fn load_daily(ui: &VocabApp, st: &mut VocabState) {
    if let Some(d) = st.dict.daily_word() {
        ui.set_daily_word(d.word.clone().into());
        ui.set_daily_phonetic(fmt_phonetic(&d.phonetic).into());
        ui.set_daily_bnc(if d.bnc > 0 { format!("BNC #{}", d.bnc) } else { String::new() }.into());
        ui.set_daily_summary(d.summary_line().into());
        let first_en = d.definition.lines().next().unwrap_or("").to_string();
        ui.set_daily_en_def(first_en.into());
    }
}

fn reload_dict(ui: &VocabApp, st: &mut VocabState) {
    update_stats(ui, st);
    let q = ui.get_search_query().trim().to_string();
    let total = st.dict.total_count();
    if total > 0 {
        ui.set_dict_badge(format!("{}k", total / 1000).into());
    } else {
        ui.set_dict_badge(if st.zh { "缺失" } else { "N/A" }.into());
    }
    let mut hits = if q.is_empty() {
        translate_shared::dict::DAILY_WORDS
            .iter()
            .take(12)
            .filter_map(|w| st.dict.lookup_exact(w))
            .collect()
    } else {
        st.dict.search_rich(&q, 16)
    };
    if !q.is_empty() {
        let mut merged: Vec<RichDictEntry> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let push_unique = |list: &mut Vec<RichDictEntry>, seen: &mut std::collections::HashSet<String>, h: RichDictEntry| {
            let key = format!("{}\n{}", h.word.trim().to_ascii_lowercase(), h.source_tag.trim());
            if seen.insert(key) {
                list.push(h);
            }
        };
        if st.online_query == q {
            for h in &st.online_hits {
                push_unique(&mut merged, &mut seen, h.clone());
            }
        }
        // Check local dict cache (previously online-fetched unseen nouns — NOT in user's vocab book)
        for c in st.db.search_dict_cache(&q, 12) {
            let k = format!("{}\n{}", c.entry.source_tag, c.entry.word);
            if !c.examples.is_empty() {
                st.online_examples.entry(k).or_insert(c.examples);
            }
            push_unique(&mut merged, &mut seen, c.entry);
        }
        for h in hits.drain(..) {
            push_unique(&mut merged, &mut seen, h);
        }
        // Sort exact case-insensitive headword matches first while preserving relative source order
        let q_low = q.to_ascii_lowercase();
        merged.sort_by_key(|h| if h.word.trim().to_ascii_lowercase() == q_low { 0 } else { 1 });
        hits = merged;
    }
    st.dict_hits = hits;
    let extras = if !q.is_empty() && st.dict_hits.len() > 1 {
        (st.dict_hits.len() - 1) as i32
    } else {
        0
    };
    ui.set_dict_extra_count(extras);
    if q.is_empty() {
        ui.set_dict_expanded(false);
    }
    let cnt_lbl = if st.dict_hits.is_empty() {
        if st.zh { "0 条" } else { "0 hits" }.to_string()
    } else if !q.is_empty() && !ui.get_dict_expanded() {
        if st.zh { "1 条核心" } else { "1 core" }.to_string()
    } else if st.zh {
        format!("{} 条", st.dict_hits.len())
    } else {
        format!("{} hits", st.dict_hits.len())
    };
    ui.set_dict_hit_count(cnt_lbl.into());

    let rows: Vec<DictListRow> = st
        .dict_hits
        .iter()
        .map(|h| {
            let saved = st.db.find_by_source(&h.word).ok().flatten();
            let online_key = format!("{}\n{}", h.source_tag, h.word);
            let is_online = st.online_examples.contains_key(&online_key);
            let first_tag = if is_online {
                h.source_tag.clone()
            } else {
                format_tags(&h.tags, h.oxford, st.zh).into_iter().next().unwrap_or_default()
            };
            DictListRow {
                word: h.word.clone().into(),
                phonetic: fmt_phonetic(&h.phonetic).into(),
                summary: h.summary_line().into(),
                tag_chip: first_tag.into(),
                in_vocab: saved.as_ref().map(|e| e.in_vocab).unwrap_or(false),
                starred: saved.as_ref().map(|e| e.starred).unwrap_or(false),
            }
        })
        .collect();
    ui.set_dict_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    if st.dict_sel_idx.map(|i| i >= st.dict_hits.len()).unwrap_or(true) {
        st.dict_sel_idx = if st.dict_hits.is_empty() { None } else { Some(0) };
    }
    sync_dict_detail(ui, st);
}

fn sync_dict_detail(ui: &VocabApp, st: &VocabState) {
    if let Some(idx) = st.dict_sel_idx {
        if let Some(h) = st.dict_hits.get(idx) {
            let saved = st.db.find_by_source(&h.word).ok().flatten();
            ui.set_dict_sel_idx(idx as i32);
            ui.set_editing(false);
            let tr = saved
                .as_ref()
                .map(|e| e.translation.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(h.translation.as_str());
            let ph = saved
                .as_ref()
                .map(|e| e.phonetic.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(h.phonetic.as_str());
            let online_key = format!("{}\n{}", h.source_tag, h.word);
            let is_online = st.online_examples.contains_key(&online_key);
            let ex = saved
                .as_ref()
                .map(|e| e.examples.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| st.online_examples.get(&online_key).map(String::as_str))
                .unwrap_or("");
            let ctx = saved.as_ref().map(|e| e.context.as_str()).unwrap_or("");
            let note = saved.as_ref().map(|e| e.note.as_str()).unwrap_or("");
            let stag = if is_online {
                if st.zh {
                    format!("在线 · {}", h.source_tag)
                } else {
                    format!("Online · {}", h.source_tag)
                }
            } else if st.zh {
                format!("内置词典 · {}", h.source_tag)
            } else {
                format!("Dictionary · {}", h.source_tag)
            };
            apply_detail_view(
                ui,
                st.zh,
                &h.word,
                ph,
                &stag,
                h.bnc as i64,
                h.collins as i64,
                &h.tags,
                h.oxford,
                tr,
                &h.definition,
                &h.exchange,
                ex,
                ctx,
                note,
                saved.is_some(),
                saved.as_ref().map(|e| e.in_vocab).unwrap_or(false),
                saved.as_ref().map(|e| e.mastery.as_str()).unwrap_or("new"),
                saved.as_ref().map(|e| e.starred).unwrap_or(false),
            );
            return;
        }
    }
    ui.set_dict_sel_idx(-1);
    ui.set_has_sel(false);
}

fn flash(ui: &VocabApp, msg: &str) {
    ui.set_toast_text(msg.into());
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(1600), move || {
        if let Some(ui) = w.upgrade() {
            ui.set_toast_text("".into());
        }
    });
}

fn reload(ui: &VocabApp, st: &mut VocabState) {
    let zh = st.zh;
    update_stats(ui, st);
    let scope = match ui.get_scope_idx() {
        1 => "starred",
        2 => "word",
        3 => "phrase",
        4 => "sentence",
        _ => "vocab",
    };
    let mastery = match ui.get_mastery_filter() {
        1 => "new",
        2 => "learning",
        3 => "mastered",
        _ => "all",
    };
    let filter = VocabFilter {
        scope: scope.into(),
        mastery: mastery.into(),
        query: ui.get_search_query().to_string(),
    };
    st.entries = st.db.list(&filter, 1000).unwrap_or_default();
    let cnt_lbl = if zh {
        format!("{} 条", st.entries.len())
    } else {
        format!("{} saved", st.entries.len())
    };
    ui.set_dict_hit_count(cnt_lbl.into());
    if st.selected_id.map(|id| !st.entries.iter().any(|e| e.id == id)).unwrap_or(true) {
        st.selected_id = st.entries.first().map(|e| e.id);
    }
    let rows: Vec<VocabRow> = st
        .entries
        .iter()
        .map(|e| {
            let sum = e
                .translation
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("；");
            VocabRow {
                id: e.id as i32,
                kind_label: kind_label(&e.kind, zh).into(),
                source: e.source.clone().into(),
                phonetic: fmt_phonetic(&e.phonetic).into(),
                summary: sum.into(),
                source_tag: e.source_tag.clone().into(),
                in_vocab: e.in_vocab,
                mastery: mastery_to_i32(&e.mastery),
                starred: e.starred,
            }
        })
        .collect();
    ui.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    sync_detail(ui, st);
}

fn sync_detail(ui: &VocabApp, st: &mut VocabState) {
    let cur = st
        .selected_id
        .and_then(|id| st.entries.iter().find(|e| e.id == id))
        .cloned();
    if let Some(e) = cur {
        ui.set_selected_id(e.id as i32);
        ui.set_editing(false);
        // Live-fallback enrichment for legacy entries saved before ECDICT upgrade
        let fallback = if e.english_def.is_empty() && e.kind == "word" {
            st.dict.lookup_exact(&e.source)
        } else {
            None
        };
        let ph = if !e.phonetic.is_empty() {
            e.phonetic.as_str()
        } else {
            fallback.as_ref().map(|d| d.phonetic.as_str()).unwrap_or("")
        };
        let tr = if !e.translation.is_empty() {
            e.translation.as_str()
        } else {
            fallback.as_ref().map(|d| d.translation.as_str()).unwrap_or("")
        };
        let en_def = if !e.english_def.is_empty() {
            e.english_def.as_str()
        } else {
            fallback.as_ref().map(|d| d.definition.as_str()).unwrap_or("")
        };
        let exch = if !e.exchange.is_empty() {
            e.exchange.as_str()
        } else {
            fallback.as_ref().map(|d| d.exchange.as_str()).unwrap_or("")
        };
        let tags = if !e.tags.is_empty() {
            e.tags.as_str()
        } else {
            fallback.as_ref().map(|d| d.tags.as_str()).unwrap_or("")
        };
        let ox = fallback.as_ref().map(|d| d.oxford).unwrap_or(false);
        let bnc = if e.bnc > 0 { e.bnc } else { fallback.as_ref().map(|d| d.bnc as i64).unwrap_or(0) };
        let collins = if e.collins > 0 { e.collins } else { fallback.as_ref().map(|d| d.collins as i64).unwrap_or(0) };
        let stag = if e.source_tag.is_empty() {
            kind_label(&e.kind, st.zh).to_string()
        } else {
            format!("{} · {}", kind_label(&e.kind, st.zh), e.source_tag)
        };
        apply_detail_view(
            ui,
            st.zh,
            &e.source,
            ph,
            &stag,
            bnc,
            collins,
            tags,
            ox,
            tr,
            en_def,
            exch,
            &e.examples,
            &e.context,
            &e.note,
            true,
            e.in_vocab,
            &e.mastery,
            e.starred,
        );
    } else {
        ui.set_selected_id(-1);
        ui.set_has_sel(false);
        load_daily(ui, st);
    }
}

fn entry_from_dict(h: &RichDictEntry, src_tag: &str) -> VocabEntry {
    VocabEntry {
        kind: infer_kind(&h.word).into(),
        source: h.word.clone(),
        phonetic: fmt_phonetic(&h.phonetic),
        translation: h.translation.clone(),
        english_def: h.definition.clone(),
        pos: h.pos.clone(),
        exchange: h.exchange.clone(),
        tags: if h.oxford { format!("{} oxford", h.tags).trim().to_string() } else { h.tags.clone() },
        collins: h.collins as i64,
        bnc: h.bnc as i64,
        source_tag: src_tag.into(),
        ..Default::default()
    }
}

fn copy_win_clipboard(text: &str) {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
                let p = GlobalLock(mem) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                    let _ = GlobalUnlock(mem);
                    let _ = SetClipboardData(13, Some(windows::Win32::Foundation::HANDLE(mem.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

pub fn run(user_data: PathBuf, dark: bool, zh: bool) -> Result<(), slint::PlatformError> {
    let db = VocabDb::open(&db_path(&user_data)).map_err(slint::PlatformError::Other)?;
    let ui = VocabApp::new()?;
    ui.set_is_dark(dark);

    let dict = LocalDict::new();
    let badge = if dict.has_ecdict() {
        "770k"
    } else if dict.available() {
        if zh { "离线" } else { "Offline" }
    } else {
        "N/A"
    };
    ui.set_dict_badge(badge.into());

    let st = Arc::new(Mutex::new(VocabState {
        zh,
        pinned: false,
        db,
        dict,
        dict_hits: vec![],
        dict_sel_idx: None,
        online_query: String::new(),
        online_seq: 0,
        online_hits: vec![],
        online_examples: HashMap::new(),
        auto_online_attempted: String::new(),
        debounce_gen: 0,
        entries: vec![],
        selected_id: None,
    }));
    {
        let mut g = st.lock();
        apply_lang(&ui, &mut g, zh);
        reload(&ui, &mut g);
    }

    {
        let (rw, ropen) = win_chrome::load_pane_state(&user_data, "vocab");
        ui.set_right_pane_width((rw as f32).into());
        ui.set_right_pane_open(ropen);
    }

    {
        let w = ui.as_weak();
        let ud = Some(user_data.clone());
        slint::Timer::single_shot(std::time::Duration::from_millis(25), move || {
            win_chrome::install_chrome_ex(win_chrome::ChromeOpts {
                key: "vocab",
                btn_w_dp: 196.0,
                min_w_dp: 740,
                min_h_dp: 380,
                user_data: ud,
                on_max_changed: Some(Box::new(move |zoomed| {
                    let w2 = w.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w2.upgrade() {
                            ui.set_is_maximized(zoomed);
                        }
                    });
                })),
            });
            // Raise to foreground once on open (NOT permanently locked topmost; user toggles via Pin!)
            win_chrome::focus();
        });
    }

    {
        let ud = user_data.clone();
        let w = ui.as_weak();
        ui.on_toggle_right_pane(move || {
            let Some(ui) = w.upgrade() else { return };
            let next = !ui.get_right_pane_open();
            ui.set_right_pane_open(next);
            let rw = ui.get_right_pane_width().round() as i32;
            win_chrome::save_pane_state(&ud, "vocab", rw, next);
        });
    }
    {
        let ud = user_data.clone();
        ui.on_save_pane_state(move |rw, open| {
            win_chrome::save_pane_state(&ud, "vocab", rw, open);
        });
    }

    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_pin(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            g.pinned = !g.pinned;
            ui.set_pinned(g.pinned);
            win_chrome::set_topmost(g.pinned);
        });
    }
    ui.on_minimize_window(|| win_chrome::minimize());
    ui.on_toggle_maximize(|| win_chrome::toggle_maximize());
    {
        let w = ui.as_weak();
        ui.on_close_window(move || {
            if let Some(ui) = w.upgrade() {
                let _ = ui.hide();
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_filter_changed(move || {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if ui.get_dict_mode() {
                    let cur_q = ui.get_search_query().trim().to_string();
                    if g.online_query != cur_q {
                        g.online_hits.clear();
                        g.online_examples.clear();
                        g.online_query.clear();
                        ui.set_online_loading(false);
                    }
                    if g.auto_online_attempted != cur_q {
                        g.auto_online_attempted.clear();
                    }
                    reload_dict(&ui, &mut g);
                    if g.dict_hits.is_empty() && should_auto_lookup(&cur_q) && g.auto_online_attempted != cur_q {
                        g.debounce_gen += 1;
                        let my_gen = g.debounce_gen;
                        let my_q = cur_q.clone();
                        let st_t = st.clone();
                        let w_t = ui.as_weak();
                        slint::Timer::single_shot(std::time::Duration::from_millis(550), move || {
                            let Some(ui) = w_t.upgrade() else { return };
                            let mut g = st_t.lock();
                            if g.debounce_gen != my_gen || !ui.get_dict_mode() {
                                return;
                            }
                            if ui.get_search_query().trim() != my_q || !g.dict_hits.is_empty() {
                                return;
                            }
                            if g.auto_online_attempted != my_q {
                                trigger_online_lookup(&ui, &mut g, &my_q);
                            }
                        });
                    }
                } else {
                    reload(&ui, &mut g);
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_search_dict(move || {
            if let Some(ui) = w.upgrade() {
                ui.set_dict_mode(true);
                ui.set_dict_expanded(false);
                let mut g = st.lock();
                let cur_q = ui.get_search_query().trim().to_string();
                if g.online_query != cur_q {
                    g.online_hits.clear();
                    g.online_examples.clear();
                    g.online_query.clear();
                    ui.set_online_loading(false);
                }
                g.dict_sel_idx = Some(0);
                g.debounce_gen += 1;
                reload_dict(&ui, &mut g);
                if !cur_q.is_empty() && g.dict_hits.is_empty() && (g.auto_online_attempted != cur_q || !ui.get_online_loading()) {
                    trigger_online_lookup(&ui, &mut g, &cur_q);
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_online_lookup(move || {
            let Some(ui) = w.upgrade() else { return };
            let q = ui.get_search_query().trim().to_string();
            if q.is_empty() {
                return;
            }
            let mut g = st.lock();
            g.debounce_gen += 1;
            trigger_online_lookup(&ui, &mut g, &q);
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_dict_mode_changed(move |on| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if on {
                    reload_dict(&ui, &mut g);
                } else {
                    reload(&ui, &mut g);
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_dict_toggle_expand(move || {
            if let Some(ui) = w.upgrade() {
                let next = !ui.get_dict_expanded();
                ui.set_dict_expanded(next);
                let mut g = st.lock();
                let q = ui.get_search_query().trim().to_string();
                let lbl = if !q.is_empty() && !next {
                    if g.zh { "1 条核心" } else { "1 core" }.to_string()
                } else if g.zh {
                    format!("{} 条", g.dict_hits.len())
                } else {
                    format!("{} hits", g.dict_hits.len())
                };
                ui.set_dict_hit_count(lbl.into());
                let _ = &mut g;
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_dict_select(move |idx| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                let i = idx.max(0) as usize;
                g.dict_sel_idx = Some(i);
                sync_dict_detail(&ui, &g);
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_open_daily_word(move || {
            if let Some(ui) = w.upgrade() {
                let dw = ui.get_daily_word().to_string();
                ui.set_search_query(dw.into());
                ui.set_dict_mode(true);
                ui.set_dict_expanded(false);
                let mut g = st.lock();
                g.dict_sel_idx = Some(0);
                reload_dict(&ui, &mut g);
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_select_row(move |id| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                g.selected_id = Some(id as i64);
                sync_detail(&ui, &mut g);
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_cycle_row_mastery(move |id| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if let Ok(Some(e)) = g.db.get(id as i64) {
                    let next = next_mastery(&e.mastery);
                    let _ = g.db.set_flags(id as i64, None, Some(next), None);
                }
                reload(&ui, &mut g);
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_row_star(move |id| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if let Ok(Some(e)) = g.db.get(id as i64) {
                    let _ = g.db.set_flags(id as i64, None, None, Some(!e.starred));
                }
                reload(&ui, &mut g);
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_det_vocab(move || {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                let next = !ui.get_det_in_vocab();
                if ui.get_dict_mode() {
                    if let Some(idx) = g.dict_sel_idx {
                        if let Some(h) = g.dict_hits.get(idx).cloned() {
                            let tag = if g.zh { format!("内置词典 · {}", h.source_tag) } else { format!("Dict · {}", h.source_tag) };
                            let mut rich = entry_from_dict(&h, &tag);
                            if let Some(ex) = g.online_examples.get(&format!("{}\n{}", h.source_tag, h.word)) {
                                rich.source_tag = if g.zh { format!("在线 · {}", h.source_tag) } else { format!("Online · {}", h.source_tag) };
                                if !ex.is_empty() {
                                    rich.examples = ex.clone();
                                }
                            }
                            let _ = g.db.upsert_rich(&rich, Some(next), None);
                            reload_dict(&ui, &mut g);
                            flash(&ui, if g.zh { if next { "已加入生词本" } else { "已移出生词本" } } else if next { "Added to vocabulary" } else { "Removed" });
                        }
                    }
                } else if let Some(id) = g.selected_id {
                    let _ = g.db.set_flags(id, Some(next), None, None);
                    reload(&ui, &mut g);
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_det_star(move || {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                let next = !ui.get_det_starred();
                if ui.get_dict_mode() {
                    if let Some(idx) = g.dict_sel_idx {
                        if let Some(h) = g.dict_hits.get(idx).cloned() {
                            let tag = if g.zh { format!("内置词典 · {}", h.source_tag) } else { format!("Dict · {}", h.source_tag) };
                            let mut rich = entry_from_dict(&h, &tag);
                            if let Some(ex) = g.online_examples.get(&format!("{}\n{}", h.source_tag, h.word)) {
                                rich.source_tag = if g.zh { format!("在线 · {}", h.source_tag) } else { format!("Online · {}", h.source_tag) };
                                if !ex.is_empty() {
                                    rich.examples = ex.clone();
                                }
                            }
                            let exists = g.db.find_by_source(&h.word).ok().flatten().is_some();
                            let add_v = if exists { None } else { Some(false) };
                            let _ = g.db.upsert_rich(&rich, add_v, Some(next));
                            reload_dict(&ui, &mut g);
                            flash(&ui, if g.zh { if next { "已收藏" } else { "已取消收藏" } } else if next { "Starred" } else { "Unstarred" });
                        }
                    }
                } else if let Some(id) = g.selected_id {
                    let _ = g.db.set_flags(id, None, None, Some(next));
                    reload(&ui, &mut g);
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_set_det_mastery(move |idx| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if ui.get_dict_mode() {
                    let src = ui.get_det_source().to_string();
                    if let Ok(Some(e)) = g.db.find_by_source(&src) {
                        let _ = g.db.set_flags(e.id, None, Some(i32_to_mastery(idx)), None);
                        reload_dict(&ui, &mut g);
                    }
                } else if let Some(id) = g.selected_id {
                    let _ = g.db.set_flags(id, None, Some(i32_to_mastery(idx)), None);
                    reload(&ui, &mut g);
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_save_detail(move || {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if ui.get_dict_mode() {
                    if let Some(idx) = g.dict_sel_idx {
                        if let Some(h) = g.dict_hits.get(idx).cloned() {
                            let tag = if g.zh { format!("内置词典 · {}", h.source_tag) } else { format!("Dict · {}", h.source_tag) };
                            let mut rich = entry_from_dict(&h, &tag);
                            rich.translation = ui.get_det_translation().to_string();
                            rich.context = ui.get_det_context().to_string();
                            rich.note = ui.get_det_note().to_string();
                            let _ = g.db.upsert_rich(&rich, None, None);
                            ui.set_editing(false);
                            reload_dict(&ui, &mut g);
                            flash(&ui, if g.zh { "已保存" } else { "Saved" });
                        }
                    }
                } else if let Some(id) = g.selected_id {
                    if let Ok(Some(mut e)) = g.db.get(id) {
                        e.translation = ui.get_det_translation().to_string();
                        e.context = ui.get_det_context().to_string();
                        e.note = ui.get_det_note().to_string();
                        let _ = g.db.update_entry(&e);
                        ui.set_editing(false);
                        reload(&ui, &mut g);
                        flash(&ui, if g.zh { "已保存" } else { "Saved" });
                    }
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_delete_selected(move || {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                if let Some(id) = g.selected_id {
                    let _ = g.db.delete(id);
                    g.selected_id = None;
                    reload(&ui, &mut g);
                    flash(&ui, if g.zh { "已删除" } else { "Deleted" });
                }
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_copy_selected(move || {
            if let Some(ui) = w.upgrade() {
                let text = format!("{} {}\n{}", ui.get_det_source(), ui.get_det_phonetic(), ui.get_det_translation());
                copy_win_clipboard(text.trim());
                flash(&ui, if st.lock().zh { "已复制" } else { "Copied" });
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_add_submit(move || {
            if let Some(ui) = w.upgrade() {
                let src = ui.get_add_source().trim().to_string();
                if src.is_empty() {
                    flash(&ui, if st.lock().zh { "请先填写原文" } else { "Source text is required" });
                    return;
                }
                let kind = match ui.get_add_kind() {
                    1 => "phrase",
                    2 => "sentence",
                    _ => infer_kind(&src),
                };
                let mut g = st.lock();
                let src_tag = if g.zh { "手动新增" } else { "Manual" };
                let mut entry = VocabEntry {
                    kind: kind.into(),
                    source: src.clone(),
                    translation: ui.get_add_trans().to_string(),
                    note: ui.get_add_note().to_string(),
                    source_tag: src_tag.into(),
                    ..Default::default()
                };
                if let Some(d) = g.dict.lookup_exact(&src) {
                    if entry.translation.trim().is_empty() {
                        entry.translation = d.translation;
                    }
                    entry.phonetic = fmt_phonetic(&d.phonetic);
                    entry.english_def = d.definition;
                    entry.pos = d.pos;
                    entry.exchange = d.exchange;
                    entry.tags = if d.oxford { format!("{} oxford", d.tags).trim().to_string() } else { d.tags };
                    entry.collins = d.collins as i64;
                    entry.bnc = d.bnc as i64;
                }
                if let Ok(saved) = g.db.upsert_rich(&entry, Some(ui.get_add_in_vocab()), Some(ui.get_add_starred())) {
                    g.selected_id = Some(saved.id);
                    ui.set_dict_mode(false);
                    ui.set_add_source("".into());
                    ui.set_add_trans("".into());
                    ui.set_add_note("".into());
                    ui.set_show_add(false);
                    reload(&ui, &mut g);
                    flash(&ui, if g.zh { "已添加到词库" } else { "Added to vocabulary" });
                }
            }
        });
    }
    {
        let st = st.clone();
        let ud = user_data.clone();
        let w = ui.as_weak();
        ui.on_export_csv(move || {
            let out = ud.join("vocab-export.csv");
            if let Some(ui) = w.upgrade() {
                let g = st.lock();
                match g.db.export_csv(&out) {
                    Ok(n) => flash(&ui, &if g.zh { format!("已导出 {n} 条到 vocab-export.csv") } else { format!("Exported {n} entries to vocab-export.csv") }),
                    Err(e) => flash(&ui, &if g.zh { format!("导出失败：{e}") } else { format!("Export failed: {e}") }),
                }
            }
        });
    }
    {
        let st = st.clone();
        let ud = user_data.clone();
        let w = ui.as_weak();
        ui.on_export_md(move || {
            let out = ud.join("vocab-export.md");
            if let Some(ui) = w.upgrade() {
                let g = st.lock();
                match g.db.export_markdown(&out) {
                    Ok(n) => flash(&ui, &if g.zh { format!("已导出 {n} 条到 vocab-export.md") } else { format!("Exported {n} entries to vocab-export.md") }),
                    Err(e) => flash(&ui, &if g.zh { format!("导出失败：{e}") } else { format!("Export failed: {e}") }),
                }
            }
        });
    }

    // Listen to stdin focus/refresh/setLang/close signals from Host
    {
        let st = st.clone();
        let w = ui.as_weak();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(std::io::stdin().lock()).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
                let st2 = st.clone();
                let w2 = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w2.upgrade() else { return };
                    match v.get("type").and_then(serde_json::Value::as_str).unwrap_or("") {
                        "focus" | "refresh" => {
                            let mut g = st2.lock();
                            if let Some(d) = v.get("dark").and_then(serde_json::Value::as_bool) {
                                ui.set_is_dark(d);
                            }
                            if let Some(l) = v.get("lang").and_then(serde_json::Value::as_str) {
                                let zh = l == "zh-CN" || l == "zh";
                                apply_lang(&ui, &mut g, zh);
                            }
                            if ui.get_dict_mode() {
                                reload_dict(&ui, &mut g);
                            } else {
                                reload(&ui, &mut g);
                            }
                            win_chrome::focus();
                        }
                        "setLang" => {
                            if let Some(l) = v.get("lang").and_then(serde_json::Value::as_str) {
                                let mut g = st2.lock();
                                let zh = l == "zh-CN" || l == "zh";
                                apply_lang(&ui, &mut g, zh);
                                if ui.get_dict_mode() {
                                    reload_dict(&ui, &mut g);
                                } else {
                                    reload(&ui, &mut g);
                                }
                            }
                        }
                        "onlineResult" => {
                            let mut g = st2.lock();
                            let seq = v.get("seq").and_then(Value::as_u64).unwrap_or(0);
                            if seq != g.online_seq {
                                return;
                            }
                            ui.set_online_loading(false);
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            let q = v.get("query").and_then(Value::as_str).unwrap_or("").to_string();
                            if !ok {
                                let err = v.get("error").and_then(Value::as_str).unwrap_or("error");
                                flash(&ui, err);
                                return;
                            }
                            let mut list = Vec::new();
                            let mut ex_map = HashMap::new();
                            if let Some(arr) = v.get("hits").and_then(Value::as_array) {
                                for item in arr {
                                    let word = item.get("word").and_then(Value::as_str).unwrap_or("").to_string();
                                    let stag = item.get("sourceTag").and_then(Value::as_str).unwrap_or("Online").to_string();
                                    let ex = item.get("examples").and_then(Value::as_str).unwrap_or("").to_string();
                                    if !word.is_empty() {
                                        ex_map.insert(format!("{stag}\n{word}"), ex.clone());
                                        let entry = RichDictEntry {
                                            word,
                                            phonetic: item.get("phonetic").and_then(Value::as_str).unwrap_or("").to_string(),
                                            translation: item.get("translation").and_then(Value::as_str).unwrap_or("").to_string(),
                                            exchange: item.get("exchange").and_then(Value::as_str).unwrap_or("").to_string(),
                                            source_tag: stag,
                                            is_zh: item.get("isZh").and_then(Value::as_bool).unwrap_or(false),
                                            ..Default::default()
                                        };
                                        // Cache unseen online results in local dict_cache (does NOT add to 生词本!)
                                        let _ = g.db.upsert_dict_cache(&entry, &ex);
                                        list.push(entry);
                                    }
                                }
                            }
                            g.online_query = q;
                            g.online_hits = list;
                            g.online_examples.extend(ex_map);
                            g.dict_sel_idx = Some(0);
                            if g.online_hits.len() > 1 {
                                ui.set_dict_expanded(true);
                            }
                            ui.set_dict_mode(true);
                            reload_dict(&ui, &mut g);
                        }
                        "close" => {
                            let _ = ui.hide();
                        }
                        _ => {}
                    }
                });
            }
        });
    }

    ui.run()
}
