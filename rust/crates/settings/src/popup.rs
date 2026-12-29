//! On-demand pure-Rust translation popup (`Translate.exe --popup`).
//! Layout A (approved): frameless 520px window with 3 tabs:
//!   - 翻译 (multi-engine cards configured in Settings — NO chip bar inside popup, NO `+` on 存词)
//!   - 文献翻译 (style switcher: 严谨学术 / 通顺易读 / 精简要点 + structured term cards with 存词)
//!   - 英语批改 (word-level inline diff + 修正版/更自然/更书面/更简短 switcher + structured notes)

use crate::win_chrome;
use parking_lot::Mutex;
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::io::{BufRead, BufReader, Write};
use std::rc::Rc;
use std::sync::Arc;
use translate_shared::diff::{word_diff, DiffSpan};

slint::slint! {
    import { ScrollView } from "std-widgets.slint";

    export struct CardDefRow {
        pos: string,
        primary: string,
        extra: string,
    }

    export struct EngineCardData {
        id: string,
        name: string,
        tag: string,
        ms: string,
        loading: bool,
        ok: bool,
        skipped: bool,
        deferred: bool,
        error: string,
        text: string,
        headline: string,
        phonetics: string,
        defs-text: string,
        defs: [CardDefRow],
        inflections: string,
        examples-text: string,
        examples: [string],
        collapsed: bool,
    }

    export struct FollowUpItem {
        is-user: bool,
        text: string,
        rich: styled-text,
        meta: string,
    }

    export struct TermCardData {
        term: string,
        translation: string,
        note: string,
    }

    export struct DiffTokenData {
        text: string,
        kind: int, // 0 equal, 1 delete, 2 insert
    }

    export struct PracticeNoteData {
        issue: string,
        reason: string,
    }

    export component PopupApp inherits Window {
        title: "Translate";
        icon: @image-url("../assets/app-mark-48.svg");
        no-frame: true;
        default-font-family: "Microsoft YaHei UI";
        preferred-width: 520px;
        preferred-height: 600px;
        min-width: 360px;
        min-height: 300px;
        background: c-app;

        in-out property <bool> is-dark: false;
        in-out property <bool> is-zh: false;
        in-out property <bool> is-maximized: false;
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
        property <color> c-accent-hover: is-dark ? #51bea0 : #007a5f;
        property <color> c-accent-soft: is-dark ? #3fae902b : #00896d1f;
        property <color> c-accent-text: is-dark ? rgb(110, 204, 176) : #006c54;
        property <color> c-on-accent: is-dark ? #061a14 : #fcfcfc;
        property <color> c-warn-soft: is-dark ? #eba94128 : #df911a24;
        property <color> c-warn-text: is-dark ? #edbf71 : #8d5406;
        property <color> c-warn: is-dark ? #eba941 : #df911a;
        property <color> c-del-bg: is-dark ? #e8605b38 : #d33b361f;
        property <color> c-del-fg: is-dark ? #f58b84 : #ba2b28;
        property <color> c-add-bg: is-dark ? #44b78238 : #2b966724;
        property <color> c-add-fg: is-dark ? #70ca9c : #176e4a;
        property <color> c-success: is-dark ? #44b782 : #2b9667;

        in-out property <int> active-tab: 0; // 0 translate | 1 literature | 2 practice
        in-out property <bool> pinned: true;
        in-out property <string> detected-lang: "Auto";
        in-out property <string> target-lang: "English";
        in-out property <int> target-idx: 0;
        in-out property <[string]> target-labels: ["Auto", "Chinese", "English", "Japanese", "Korean", "French", "German", "Spanish", "Russian"];
        in-out property <[string]> tab-labels: ["Translate", "Literature", "Practice"];
        in-out property <[string]> prac-ver-labels: ["Corrected", "Natural", "Formal", "Concise"];
        in-out property <string> source-text: "";
        in-out property <bool> src-in-vocab: false;
        in-out property <bool> src-starred: false;
        in-out property <string> status-auto-copy: "Off";
        in-out property <string> toast-text: "";

        // Translate tab
        in-out property <[EngineCardData]> cards: [];

        // Literature tab (single rigorous academic translation + independent follow-up Q&A)
        in-out property <bool> lit-loading: false;
        in-out property <string> lit-translation: "";
        in-out property <string> lit-error: "";
        in-out property <string> lit-meta: "";
        in-out property <[TermCardData]> lit-terms: [];
        in-out property <string> lit-question: "";
        in-out property <bool> lit-ask-loading: false;
        in-out property <string> lit-ask-error: "";
        in-out property <[FollowUpItem]> lit-followups: [];
        in-out property <int> lit-sub-tab: 0; // 0 rigorous translation | 1 follow-up Q&A

        // Practice tab
        in-out property <string> prac-source-zh: "";
        in-out property <string> prac-user-en: "";
        in-out property <bool> prac-loading: false;
        in-out property <string> prac-error: "";
        in-out property <string> prac-meta: "";
        in-out property <string> prac-summary: "";
        in-out property <int> prac-ver-idx: 0; // 0 corrected | 1 natural | 2 formal | 3 concise
        in-out property <string> prac-active-text: "";
        in-out property <[DiffTokenData]> prac-diff: [];
        in-out property <[PracticeNoteData]> prac-notes: [];

        callback toggle-pin();
        callback open-vocab();
        callback minimize-window();
        callback toggle-maximize();
        callback close-window();
        callback target-changed(int);
        callback swap-target();
        callback translate-clicked();
        callback toggle-source-vocab();
        callback toggle-source-star();
        callback merge-source-lines();
        callback copy-text(string);
        callback save-card-vocab(string, string, string, string, string, string);
        callback save-star(string, string, string, string, string, string);
        callback toggle-card-collapse(int);
        callback translate-ai-card();
        callback run-literature();
        callback ask-literature-followup();
        callback clear-literature-followup();
        callback run-practice();
        callback fill-practice-example();
        callback prac-version-changed(int);

        FocusScope {
            key-pressed(ev) => {
                if ev.text == Key.Escape {
                    close-window();
                    return accept;
                }
                if ev.modifiers.control && ev.text == Key.Return {
                    if active-tab == 0 { translate-clicked(); }
                    else if active-tab == 1 {
                        if lit-sub-tab == 1 { if !lit-ask-loading { ask-literature-followup(); } }
                        else { if !lit-loading { run-literature(); } }
                    }
                    else { run-practice(); }
                    return accept;
                }
                reject
            }

            Rectangle {
                width: 100%;
                height: 100%;
                background: c-app;

                VerticalLayout {
                    // ---- 32px frameless title bar (native WM_NCHITTEST drag) ----
                    Rectangle {
                        height: 32px;
                        background: c-app;
                        HorizontalLayout {
                            Rectangle {
                                horizontal-stretch: 1;
                                HorizontalLayout {
                                    padding-left: 12px;
                                    spacing: 8px;
                                    alignment: start;
                                    Image {
                                        source: @image-url("../assets/app-mark-16.svg");
                                        width: 16px; height: 16px; y: 8px;
                                    }
                                    Text {
                                        text: "Translate";
                                        font-size: 12px;
                                        font-weight: 500;
                                        color: c-fg3;
                                        vertical-alignment: center;
                                    }
                                }
                            }
                            // Pin button (crisp Lucide SVG, no red emoji)
                            Rectangle {
                                width: 34px; height: 32px;
                                background: pinned ? c-accent-soft : (pin-ta.has-hover ? c-hover : transparent);
                                Image {
                                    source: @image-url("../assets/icons/pin.svg");
                                    width: 13px; height: 13px; x: 10.5px; y: 9.5px;
                                    colorize: pinned ? c-accent-text : c-fg3;
                                }
                                pin-ta := TouchArea { mouse-cursor: pointer; clicked => { toggle-pin(); } }
                            }
                            // Vocab shortcut button
                            Rectangle {
                                width: 34px; height: 32px;
                                background: vb-ta.has-hover ? c-hover : transparent;
                                Image {
                                    source: @image-url("../assets/icons/languages.svg");
                                    width: 14px; height: 14px; x: 10px; y: 9px;
                                    colorize: vb-ta.has-hover ? c-fg : c-fg3;
                                }
                                vb-ta := TouchArea { mouse-cursor: pointer; clicked => { open-vocab(); } }
                            }
                            // Minimize
                            Rectangle {
                                width: 36px; height: 32px;
                                background: min-ta.has-hover ? c-hover : transparent;
                                Image {
                                    source: @image-url("../assets/icons/minus.svg");
                                    width: 13px; height: 13px; x: 11.5px; y: 9.5px;
                                    colorize: c-fg3;
                                }
                                min-ta := TouchArea { mouse-cursor: pointer; clicked => { minimize-window(); } }
                            }
                            // Maximize / Restore
                            Rectangle {
                                width: 36px; height: 32px;
                                background: max-ta.has-hover ? c-hover : transparent;
                                Image {
                                    source: is-maximized
                                        ? @image-url("../assets/icons/restore.svg")
                                        : @image-url("../assets/icons/maximize.svg");
                                    width: 12px; height: 12px; x: 12px; y: 10px;
                                    colorize: c-fg3;
                                }
                                max-ta := TouchArea { mouse-cursor: pointer; clicked => { toggle-maximize(); } }
                            }
                            // Close
                            Rectangle {
                                width: 36px; height: 32px;
                                background: cls-ta.has-hover ? #db2c2b : transparent;
                                Image {
                                    source: @image-url("../assets/icons/x-win.svg");
                                    width: 13px; height: 13px; x: 11.5px; y: 9.5px;
                                    colorize: cls-ta.has-hover ? #ffffff : c-fg3;
                                }
                                cls-ta := TouchArea { mouse-cursor: pointer; clicked => { close-window(); } }
                            }
                        }
                    }

                    // ---- Segmented Tab Bar: 翻译 | 文献翻译 | 英语批改 ----
                    HorizontalLayout {
                        padding-left: 12px; padding-right: 12px;
                        padding-top: 8px; padding-bottom: 4px;
                        Rectangle {
                            height: 32px;
                            border-radius: 8px;
                            background: c-sunken;
                            border-width: 1px;
                            border-color: c-line-soft;
                            HorizontalLayout {
                                padding: 2px; spacing: 2px;
                                for lbl[i] in tab-labels: Rectangle {
                                    horizontal-stretch: 1;
                                    border-radius: 6px;
                                    background: active-tab == i ? c-surface : transparent;
                                    border-width: active-tab == i ? 1px : 0px;
                                    border-color: c-line-soft;
                                    Text {
                                        text: lbl;
                                        font-size: 12px;
                                        font-weight: active-tab == i ? 600 : 400;
                                        color: active-tab == i ? c-fg : c-fg3;
                                        horizontal-alignment: center;
                                        vertical-alignment: center;
                                    }
                                    TouchArea { mouse-cursor: pointer; clicked => { active-tab = i; } }
                                }
                            }
                        }
                    }

                    // ---- Scrollable Body ----
                    Rectangle {
                        vertical-stretch: 1;
                        clip: true;
                        body-sv := ScrollView {
                            width: 100%;
                            height: 100%;
                            horizontal-scrollbar-policy: always-off;
                        VerticalLayout {
                            width: body-sv.visible-width;
                            padding: 12px;
                            padding-top: 8px;
                            spacing: 8px;
                            alignment: start;

                            // ==================== TAB 0: 翻译 ====================
                            if active-tab == 0: VerticalLayout {
                                spacing: 8px;

                                // Source card
                                Rectangle {
                                    border-radius: 10px;
                                    background: c-surface;
                                    border-width: 1px;
                                    border-color: c-line-soft;

                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 8px;

                                        HorizontalLayout {
                                            spacing: 6px;
                                            alignment: space-between;
                                            HorizontalLayout {
                                                spacing: 6px;
                                                Rectangle {
                                                    height: 22px; border-radius: 5px; background: c-sunken;
                                                    HorizontalLayout {
                                                        padding-left: 8px; padding-right: 8px;
                                                        Text { text: detected-lang; font-size: 12px; color: c-fg2; vertical-alignment: center; }
                                                    }
                                                }
                                                Text { text: "→"; font-size: 12px; color: c-fg4; vertical-alignment: center; }
                                                target-btn := Rectangle {
                                                    height: 22px; border-radius: 5px; background: t-ta.has-hover ? c-hover : c-sunken;
                                                    HorizontalLayout {
                                                        padding-left: 8px; padding-right: 6px; spacing: 3px;
                                                        Text { text: target-labels[target-idx]; font-size: 12px; color: c-fg; vertical-alignment: center; }
                                                        VerticalLayout {
                                                            alignment: center;
                                                            Image {
                                                                source: @image-url("../assets/icons/chevron-down.svg");
                                                                width: 12px; height: 12px; colorize: c-fg3;
                                                            }
                                                        }
                                                    }
                                                    t-ta := TouchArea {
                                                        mouse-cursor: pointer;
                                                        clicked => { target-pop.show(); }
                                                    }
                                                    target-pop := PopupWindow {
                                                        x: 0px;
                                                        y: target-btn.height + 4px;
                                                        width: 136px;
                                                        close-policy: close-on-click-outside;

                                                        Rectangle {
                                                            border-radius: 8px;
                                                            background: c-raised;
                                                            border-width: 1px;
                                                            border-color: c-line;
                                                            drop-shadow-blur: 14px;
                                                            drop-shadow-offset-y: 6px;
                                                            drop-shadow-color: #00000024;

                                                            VerticalLayout {
                                                                padding: 4px;
                                                                spacing: 1px;
                                                                for opt[idx] in target-labels: Rectangle {
                                                                    height: 28px;
                                                                    border-radius: 5px;
                                                                    background: opt-ta.has-hover ? c-hover : (idx == target-idx ? c-accent-soft : transparent);
                                                                    HorizontalLayout {
                                                                        padding-left: 8px; padding-right: 8px; spacing: 6px;
                                                                        Text {
                                                                            text: opt;
                                                                            font-size: 12px;
                                                                            font-weight: idx == target-idx ? 500 : 400;
                                                                            color: idx == target-idx ? c-accent-text : c-fg;
                                                                            vertical-alignment: center;
                                                                            horizontal-stretch: 1;
                                                                        }
                                                                        if idx == target-idx: VerticalLayout {
                                                                            alignment: center;
                                                                            Image {
                                                                                source: @image-url("../assets/icons/check.svg");
                                                                                width: 13px; height: 13px; colorize: c-accent-text;
                                                                            }
                                                                        }
                                                                    }
                                                                    opt-ta := TouchArea {
                                                                        mouse-cursor: pointer;
                                                                        clicked => {
                                                                            target-idx = idx;
                                                                            target-changed(idx);
                                                                            target-pop.close();
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Rectangle {
                                                height: 22px; border-radius: 5px;
                                                background: clr-ta.has-hover ? c-hover : transparent;
                                                HorizontalLayout {
                                                    padding-left: 6px; padding-right: 6px;
                                                    Text { text: is-zh ? "清空" : "Clear"; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                                                }
                                                clr-ta := TouchArea {
                                                    mouse-cursor: pointer;
                                                    clicked => { source-text = ""; }
                                                }
                                            }
                                        }

                                        src-box := Rectangle {
                                            height: max(54px, src-sizer.preferred-height + 8px);
                                            clip: true;
                                            // Invisible Text mirror drives rock-solid wrapped height for mixed CJK + ASCII
                                            src-sizer := Text {
                                                x: 0px; y: 0px;
                                                width: parent.width;
                                                text: root.source-text + (root.source-text == "" ? "" : " ");
                                                font-size: 14px;
                                                wrap: word-wrap;
                                                visible: false;
                                            }
                                            src-input := TextInput {
                                                x: 0px; y: 0px;
                                                width: parent.width;
                                                height: parent.height;
                                                text <=> root.source-text;
                                                font-size: 14px;
                                                color: c-fg;
                                                wrap: word-wrap;
                                                single-line: false;
                                                selection-background-color: c-accent;
                                                selection-foreground-color: c-on-accent;
                                                accepted => { translate-clicked(); }
                                            }
                                            if source-text == "" && !src-input.has-focus: Text {
                                                x: 0px; y: 0px; width: parent.width;
                                                text: is-zh ? "输入或粘贴要翻译的单词、短语或句子…（Ctrl+Enter 翻译）" : "Type or paste a word, phrase, or sentence… (Ctrl+Enter)";
                                                font-size: 13px;
                                                color: c-fg4;
                                                wrap: word-wrap;
                                            }
                                        }

                                        Rectangle { height: 1px; background: c-line-soft; }

                                        HorizontalLayout {
                                            spacing: 6px;
                                            alignment: space-between;
                                            HorizontalLayout {
                                                spacing: 6px;
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: src-in-vocab ? c-accent-soft : c-sunken;
                                                    border-width: 1px;
                                                    border-color: src-in-vocab ? transparent : c-line-soft;
                                                    HorizontalLayout {
                                                        padding-left: 8px; padding-right: 8px;
                                                        Text {
                                                            text: src-in-vocab ? (is-zh ? "已在生词本" : "In vocab") : (is-zh ? "加入生词本" : "Add to vocab");
                                                            font-size: 12px;
                                                            color: src-in-vocab ? c-accent-text : c-fg2;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    TouchArea { mouse-cursor: pointer; clicked => { toggle-source-vocab(); } }
                                                }
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: src-starred ? c-warn-soft : c-sunken;
                                                    border-width: 1px;
                                                    border-color: src-starred ? transparent : c-line-soft;
                                                    HorizontalLayout {
                                                        padding-left: 8px; padding-right: 8px;
                                                        Text {
                                                            text: src-starred ? (is-zh ? "★ 已收藏" : "★ Starred") : (is-zh ? "☆ 收藏" : "☆ Star");
                                                            font-size: 12px;
                                                            color: src-starred ? c-warn-text : c-fg2;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    TouchArea { mouse-cursor: pointer; clicked => { toggle-source-star(); } }
                                                }
                                                if source-text != "": Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: mgl0.has-hover ? c-accent-soft : c-sunken;
                                                    border-width: 1px; border-color: c-line-soft;
                                                    HorizontalLayout {
                                                        padding-left: 7px; padding-right: 7px;
                                                        Text {
                                                            text: is-zh ? "合并换行" : "Merge lines";
                                                            font-size: 11px; color: mgl0.has-hover ? c-accent-text : c-fg2;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    mgl0 := TouchArea { mouse-cursor: pointer; clicked => { merge-source-lines(); } }
                                                }
                                            }
                                            HorizontalLayout {
                                                spacing: 6px;
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: cpo-ta.has-hover ? c-hover : transparent;
                                                    HorizontalLayout {
                                                        padding-left: 8px; padding-right: 8px;
                                                        Text { text: is-zh ? "复制" : "Copy"; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                                                    }
                                                    cpo-ta := TouchArea { mouse-cursor: pointer; clicked => { copy-text(source-text); } }
                                                }
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: trb-ta.has-hover ? c-accent-hover : c-accent;
                                                    HorizontalLayout {
                                                        padding-left: 12px; padding-right: 12px;
                                                        Text { text: is-zh ? "翻译" : "Translate"; font-size: 12px; font-weight: 500; color: c-on-accent; vertical-alignment: center; }
                                                    }
                                                    trb-ta := TouchArea { mouse-cursor: pointer; clicked => { translate-clicked(); } }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Empty guide card so Tab 0 never shows a blank void before first translation
                                if cards.length == 0: Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 14px; spacing: 8px;
                                        Text { text: is-zh ? "多引擎对照翻译" : "Multi-engine translate"; font-size: 13px; font-weight: 600; color: c-fg2; }
                                        HorizontalLayout {
                                            spacing: 6px; alignment: start; padding-top: 2px;
                                            Rectangle {
                                                height: 26px; border-radius: 6px; background: c-accent-soft;
                                                HorizontalLayout {
                                                    padding-left: 10px; padding-right: 10px;
                                                    Text { text: is-zh ? "试试：empirical" : "Try: empirical"; font-size: 12px; font-weight: 500; color: c-accent-text; vertical-alignment: center; }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { source-text = "empirical"; translate-clicked(); } }
                                            }
                                            Rectangle {
                                                height: 26px; border-radius: 6px; background: c-raised; border-width: 1px; border-color: c-line;
                                                HorizontalLayout {
                                                    padding-left: 10px; padding-right: 10px;
                                                    Text { text: is-zh ? "打开生词本" : "Open vocab"; font-size: 12px; color: c-fg2; vertical-alignment: center; }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { open-vocab(); } }
                                            }
                                        }
                                    }
                                }

                                // Engine result cards (configured in Settings — NO chip bar, NO '+' on 存词)
                                for card[idx] in cards: Rectangle {
                                    border-radius: 10px;
                                    background: c-surface;
                                    border-width: 1px;
                                    border-color: c-line-soft;

                                    VerticalLayout {
                                        // Header row
                                        Rectangle {
                                            height: 34px;
                                            HorizontalLayout {
                                                padding-left: 12px; padding-right: 12px; spacing: 8px;
                                                VerticalLayout {
                                                    alignment: center;
                                                    Image {
                                                        source: card.collapsed
                                                            ? @image-url("../assets/icons/chevron-right.svg")
                                                            : @image-url("../assets/icons/chevron-down.svg");
                                                        width: 13px; height: 13px; colorize: c-fg3;
                                                    }
                                                }
                                                Text {
                                                    text: card.name;
                                                    font-size: 12px; font-weight: 600; color: c-fg; vertical-alignment: center;
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    Rectangle {
                                                        height: 18px; border-radius: 4px; background: c-sunken;
                                                        HorizontalLayout {
                                                            padding-left: 6px; padding-right: 6px;
                                                            Text { text: card.tag; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                                        }
                                                    }
                                                }
                                                Rectangle { horizontal-stretch: 1; }
                                                Text {
                                                    text: card.loading ? (is-zh ? "翻译中…" : "Translating…") : (card.deferred ? (is-zh ? "按需" : "On demand") : (card.skipped ? (is-zh ? "已跳过" : "Skipped") : card.ms));
                                                    font-size: 11px;
                                                    color: c-fg4;
                                                    vertical-alignment: center;
                                                }
                                            }
                                            TouchArea { mouse-cursor: pointer; clicked => { toggle-card-collapse(idx); } }
                                        }

                                        if !card.collapsed: VerticalLayout {
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            VerticalLayout {
                                                padding-left: 12px; padding-right: 12px;
                                                padding-top: 7px; padding-bottom: 6px;
                                                spacing: 4px;

                                                if card.loading: Text {
                                                    text: is-zh ? "正在请求…" : "Requesting…";
                                                    font-size: 12px; color: c-fg4;
                                                }
                                                if !card.loading && card.deferred: HorizontalLayout {
                                                    alignment: space-between; spacing: 8px;
                                                    Text {
                                                        text: is-zh ? "AI 按需调用" : "Auto-run off";
                                                        font-size: 12px; color: c-fg3; vertical-alignment: center; horizontal-stretch: 1; wrap: word-wrap;
                                                    }
                                                    VerticalLayout {
                                                        alignment: center;
                                                        Rectangle {
                                                            height: 24px; border-radius: 6px;
                                                            background: ai-btn.has-hover ? c-accent-hover : c-accent;
                                                            HorizontalLayout {
                                                                padding-left: 10px; padding-right: 10px;
                                                                Text { text: is-zh ? "用 AI 翻译" : "Translate with AI"; font-size: 12px; font-weight: 500; color: c-on-accent; vertical-alignment: center; }
                                                            }
                                                            ai-btn := TouchArea {
                                                                mouse-cursor: pointer;
                                                                clicked => { translate-ai-card(); }
                                                            }
                                                        }
                                                    }
                                                }
                                                if !card.loading && !card.deferred && card.skipped: Text {
                                                    text: card.error;
                                                    font-size: 12px; color: c-fg3; wrap: word-wrap;
                                                }
                                                if !card.loading && !card.deferred && !card.ok && !card.skipped: Text {
                                                    text: card.error;
                                                    font-size: 12px; color: c-del-fg; wrap: word-wrap;
                                                }
                                                if !card.loading && !card.deferred && card.ok && !card.skipped && card.phonetics != "": Text {
                                                    text: card.phonetics;
                                                    font-size: 11px; color: c-fg3; wrap: word-wrap;
                                                }
                                                if !card.loading && !card.deferred && card.ok && !card.skipped && card.headline != "": Text {
                                                    text: card.headline;
                                                    font-size: 13px; font-weight: 600; color: c-fg; wrap: word-wrap;
                                                }
                                                if !card.loading && !card.deferred && card.ok && !card.skipped && card.defs.length > 0: VerticalLayout {
                                                    spacing: 4px;
                                                    for df in card.defs: HorizontalLayout {
                                                        spacing: 7px; alignment: start;
                                                        if df.pos != "": VerticalLayout {
                                                            alignment: start;
                                                            padding-top: 1px;
                                                            Rectangle {
                                                                height: 17px; border-radius: 4px; background: c-accent-soft;
                                                                HorizontalLayout {
                                                                    padding-left: 5px; padding-right: 5px;
                                                                    Text {
                                                                        text: df.pos;
                                                                        font-size: 10px; font-weight: 600; color: c-accent-text;
                                                                        vertical-alignment: center;
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        VerticalLayout {
                                                            horizontal-stretch: 1; spacing: 1px;
                                                            Text {
                                                                text: df.primary;
                                                                font-size: 13px; font-weight: 600; color: c-fg;
                                                                wrap: word-wrap;
                                                            }
                                                            if df.extra != "": Text {
                                                                text: df.extra;
                                                                font-size: 12px; color: c-fg3;
                                                                wrap: word-wrap;
                                                            }
                                                        }
                                                    }
                                                }
                                                if !card.loading && !card.deferred && card.ok && !card.skipped && card.defs.length == 0 && card.defs-text == "" && card.text != "": Text {
                                                    text: card.text;
                                                    font-size: 13px; color: c-fg; wrap: word-wrap;
                                                }
                                                if !card.loading && !card.deferred && card.ok && !card.skipped && card.inflections != "": Text {
                                                    text: (is-zh ? "词形：" : "Forms: ") + card.inflections;
                                                    font-size: 11px; color: c-fg3; wrap: word-wrap;
                                                }
                                                if !card.loading && !card.deferred && card.ok && !card.skipped && card.examples.length > 0: VerticalLayout {
                                                    spacing: 2px; padding-top: 2px;
                                                    for ex[ei] in card.examples: HorizontalLayout {
                                                        spacing: 5px; alignment: start;
                                                        Text {
                                                            text: (ei + 1) + ".";
                                                            font-size: 11px; color: c-fg4;
                                                        }
                                                        Text {
                                                            horizontal-stretch: 1;
                                                            text: ex;
                                                            font-size: 12px; color: c-fg2; wrap: word-wrap;
                                                        }
                                                    }
                                                }

                                                if !card.loading && !card.deferred && card.ok && !card.skipped: HorizontalLayout {
                                                    alignment: end; spacing: 8px;
                                                    Rectangle {
                                                        height: 22px; border-radius: 5px;
                                                        background: ec-cp.has-hover ? c-hover : transparent;
                                                        HorizontalLayout {
                                                            padding-left: 8px; padding-right: 8px;
                                                            Text { text: is-zh ? "复制" : "Copy"; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                                                        }
                                                        ec-cp := TouchArea {
                                                            mouse-cursor: pointer;
                                                            clicked => { copy-text(card.text); }
                                                        }
                                                    }
                                                    Rectangle {
                                                        height: 22px; border-radius: 5px;
                                                        background: ec-sv.has-hover ? c-hover : transparent;
                                                        HorizontalLayout {
                                                            padding-left: 8px; padding-right: 8px;
                                                            Text { text: is-zh ? "存词" : "Save"; font-size: 12px; color: c-accent-text; vertical-alignment: center; }
                                                        }
                                                        ec-sv := TouchArea {
                                                            mouse-cursor: pointer;
                                                            clicked => { save-card-vocab(source-text, card.defs-text != "" ? card.defs-text : card.text, card.phonetics, card.examples-text, card.inflections, card.name); }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // ==================== TAB 1: 文献翻译 (同级切换：严谨学术译文 / 追问栏) ====================
                            if active-tab == 1: VerticalLayout {
                                spacing: 8px;

                                // Same-level sub-tab switcher bar (严谨学术译文 | 追问栏)
                                Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 8px;
                                        HorizontalLayout {
                                            spacing: 6px; alignment: space-between;
                                            HorizontalLayout {
                                                spacing: 6px; alignment: start;
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: lit-sub-tab == 0 ? c-accent-soft : c-sunken;
                                                    border-width: 1px;
                                                    border-color: lit-sub-tab == 0 ? transparent : c-line-soft;
                                                    HorizontalLayout {
                                                        padding-left: 9px; padding-right: 9px;
                                                        Text {
                                                            text: is-zh ? "严谨学术译文" : "Rigorous academic";
                                                            font-size: 11px;
                                                            font-weight: lit-sub-tab == 0 ? 600 : 400;
                                                            color: lit-sub-tab == 0 ? c-accent-text : c-fg2;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    TouchArea { mouse-cursor: pointer; clicked => { lit-sub-tab = 0; } }
                                                }
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: lit-sub-tab == 1 ? c-accent-soft : c-sunken;
                                                    border-width: 1px;
                                                    border-color: lit-sub-tab == 1 ? transparent : c-line-soft;
                                                    HorizontalLayout {
                                                        padding-left: 9px; padding-right: 9px;
                                                        Text {
                                                            text: lit-followups.length > 0
                                                                ? ((is-zh ? "追问栏 (" : "Follow-up (") + lit-followups.length + ")")
                                                                : (is-zh ? "追问栏" : "Follow-up Q&A");
                                                            font-size: 11px;
                                                            font-weight: lit-sub-tab == 1 ? 600 : 400;
                                                            color: lit-sub-tab == 1 ? c-accent-text : c-fg2;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    TouchArea { mouse-cursor: pointer; clicked => { lit-sub-tab = 1; } }
                                                }
                                            }
                                            if lit-sub-tab == 0: HorizontalLayout {
                                                spacing: 6px;
                                                Rectangle {
                                                    height: 24px; border-radius: 6px;
                                                    background: lit-loading ? c-sunken : c-accent;
                                                    HorizontalLayout {
                                                        padding-left: 12px; padding-right: 12px;
                                                        Text {
                                                            text: lit-loading ? (is-zh ? "翻译中…" : "Translating…") : (is-zh ? "开始翻译" : "Translate");
                                                            font-size: 12px; font-weight: 500;
                                                            color: lit-loading ? c-fg3 : c-on-accent;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    TouchArea { mouse-cursor: pointer; clicked => { if !lit-loading { run-literature(); } } }
                                                }
                                            }
                                            if lit-sub-tab == 1 && lit-followups.length > 0: Rectangle {
                                                height: 24px; border-radius: 6px; background: fc-ta.has-hover ? c-hover : transparent;
                                                HorizontalLayout {
                                                    padding-left: 6px; padding-right: 6px;
                                                    Text { text: is-zh ? "清空对话" : "Clear"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                                }
                                                fc-ta := TouchArea { mouse-cursor: pointer; clicked => { clear-literature-followup(); } }
                                            }
                                        }

                                        if lit-sub-tab == 0: VerticalLayout {
                                            spacing: 6px;
                                            Rectangle {
                                                height: max(78px, lit-sizer.preferred-height + 24px);
                                                border-radius: 6px; background: c-sunken;
                                                clip: true;
                                                lit-sizer := Text {
                                                    x: 8px; y: 8px;
                                                    width: parent.width - 16px;
                                                    text: root.source-text + (root.source-text == "" ? "" : " ");
                                                    font-size: 12px;
                                                    wrap: word-wrap;
                                                    visible: false;
                                                }
                                                lit-src-ti := TextInput {
                                                    x: 8px; y: 8px;
                                                    width: parent.width - 16px;
                                                    height: parent.height - 16px;
                                                    text <=> root.source-text;
                                                    font-size: 12px; color: c-fg; wrap: word-wrap; single-line: false;
                                                    selection-background-color: c-accent;
                                                    selection-foreground-color: c-on-accent;
                                                }
                                                if source-text == "" && !lit-src-ti.has-focus: Text {
                                                    x: 8px; y: 8px; width: parent.width - 16px;
                                                    text: is-zh ? "粘贴英文或中文论文段落、摘要或技术文档…" : "Paste a paper paragraph, abstract, or technical excerpt…";
                                                    font-size: 12px; color: c-fg4; wrap: word-wrap;
                                                }
                                            }
                                            if source-text != "": HorizontalLayout {
                                                alignment: end; spacing: 6px;
                                                Rectangle {
                                                    height: 22px; border-radius: 5px;
                                                    background: mgl1.has-hover ? c-accent-soft : c-sunken;
                                                    border-width: 1px; border-color: c-line-soft;
                                                    HorizontalLayout {
                                                        padding-left: 7px; padding-right: 7px;
                                                        Text { text: is-zh ? "合并换行" : "Merge lines"; font-size: 11px; color: mgl1.has-hover ? c-accent-text : c-fg2; vertical-alignment: center; }
                                                    }
                                                    mgl1 := TouchArea { mouse-cursor: pointer; clicked => { merge-source-lines(); } }
                                                }
                                                Rectangle {
                                                    height: 22px; border-radius: 5px; background: lclr.has-hover ? c-hover : transparent;
                                                    HorizontalLayout {
                                                        padding-left: 6px; padding-right: 6px;
                                                        Text { text: is-zh ? "清空" : "Clear"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                                    }
                                                    lclr := TouchArea { mouse-cursor: pointer; clicked => { source-text = ""; } }
                                                }
                                            }
                                        }

                                        // Compact context snippet + Follow-up input directly at top level
                                        if lit-sub-tab == 1: VerticalLayout {
                                            spacing: 8px;
                                            if source-text != "": Rectangle {
                                                border-radius: 6px; background: c-sunken;
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 8px; padding-top: 6px; padding-bottom: 6px; spacing: 6px;
                                                    Text { text: is-zh ? "当前文献：" : "Passage:"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                                    Text { text: source-text; font-size: 11px; color: c-fg2; overflow: elide; horizontal-stretch: 1; vertical-alignment: center; }
                                                }
                                            }
                                            HorizontalLayout {
                                                spacing: 6px;
                                                Rectangle {
                                                    horizontal-stretch: 1; height: 32px; border-radius: 6px; background: c-sunken;
                                                    clip: true;
                                                    lit-q-ti := TextInput {
                                                        x: 8px; y: 0px;
                                                        width: parent.width - 16px;
                                                        height: parent.height;
                                                        text <=> root.lit-question;
                                                        font-size: 12px; color: c-fg; vertical-alignment: center;
                                                        single-line: true;
                                                        selection-background-color: c-accent;
                                                        selection-foreground-color: c-on-accent;
                                                        accepted => { if !lit-ask-loading { ask-literature-followup(); } }
                                                    }
                                                    if lit-question == "" && !lit-q-ti.has-focus: Text {
                                                        x: 8px; y: 0px; width: parent.width - 16px; height: parent.height;
                                                        text: is-zh ? "输入追问，例如：这里的 significant 怎么理解？" : "Ask a follow-up, e.g. Why translate this term this way?";
                                                        font-size: 12px; color: c-fg4; vertical-alignment: center; overflow: elide;
                                                    }
                                                }
                                                Rectangle {
                                                    height: 32px; border-radius: 6px;
                                                    background: lit-ask-loading ? c-sunken : c-accent;
                                                    HorizontalLayout {
                                                        padding-left: 12px; padding-right: 12px;
                                                        Text {
                                                            text: lit-ask-loading ? (is-zh ? "思考中…" : "Thinking…") : (is-zh ? "追问" : "Ask");
                                                            font-size: 12px; font-weight: 500;
                                                            color: lit-ask-loading ? c-fg3 : c-on-accent;
                                                            vertical-alignment: center;
                                                        }
                                                    }
                                                    TouchArea { mouse-cursor: pointer; clicked => { if !lit-ask-loading { ask-literature-followup(); } } }
                                                }
                                            }
                                            if lit-ask-error != "": Text {
                                                text: lit-ask-error;
                                                font-size: 12px; color: c-del-fg; wrap: word-wrap;
                                            }
                                        }
                                    }
                                }

                                if lit-sub-tab == 0 && lit-error != "": Rectangle {
                                    border-radius: 8px; background: c-del-bg;
                                    HorizontalLayout {
                                        padding: 10px;
                                        Text { text: lit-error; font-size: 12px; color: c-del-fg; wrap: word-wrap; }
                                    }
                                }

                                if lit-sub-tab == 0 && lit-translation == "" && !lit-loading && lit-error == "": Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 4px;
                                        Text { text: is-zh ? "严谨学术译文" : "Rigorous academic translation"; font-size: 12px; font-weight: 600; color: c-fg2; }
                                    }
                                }

                                if lit-sub-tab == 0 && lit-translation != "": Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 8px;
                                        HorizontalLayout {
                                            alignment: space-between;
                                            Text { text: is-zh ? "译文" : "Translation"; font-size: 12px; font-weight: 600; color: c-fg2; }
                                            Text { text: lit-meta; font-size: 11px; color: c-fg4; }
                                        }
                                        Text { text: lit-translation; font-size: 13px; color: c-fg; wrap: word-wrap; }
                                        Rectangle { height: 1px; background: c-line-soft; }
                                        HorizontalLayout {
                                            alignment: space-between;
                                            Rectangle {
                                                height: 24px; border-radius: 6px; background: c-warn-soft;
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 8px;
                                                    Text { text: is-zh ? "收藏整句" : "Star passage"; font-size: 12px; color: c-warn-text; vertical-alignment: center; }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { save-star(source-text, lit-translation, "", "", "", is-zh ? "文献翻译" : "Literature"); } }
                                            }
                                            Rectangle {
                                                height: 24px; border-radius: 6px; background: c-raised; border-width: 1px; border-color: c-line;
                                                HorizontalLayout {
                                                    padding-left: 10px; padding-right: 10px;
                                                    Text { text: is-zh ? "复制译文" : "Copy translation"; font-size: 12px; color: c-fg; vertical-alignment: center; }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { copy-text(lit-translation); } }
                                            }
                                        }
                                    }
                                }

                                if lit-sub-tab == 0 && lit-terms.length > 0: Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 8px;
                                        Text { text: is-zh ? "术语与语境说明" : "Terms & context notes"; font-size: 12px; font-weight: 600; color: c-fg2; }
                                        for tm in lit-terms: Rectangle {
                                            border-radius: 6px; background: c-sunken;
                                            HorizontalLayout {
                                                padding: 8px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: tm.term + "  ·  " + tm.translation; font-size: 12px; font-weight: 600; color: c-fg; wrap: word-wrap; }
                                                    if tm.note != "": Text { text: tm.note; font-size: 12px; color: c-fg2; wrap: word-wrap; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    Rectangle {
                                                        height: 22px; border-radius: 5px; background: c-accent-soft;
                                                        HorizontalLayout {
                                                            padding-left: 8px; padding-right: 8px;
                                                            Text { text: is-zh ? "存词" : "Save"; font-size: 12px; color: c-accent-text; vertical-alignment: center; }
                                                        }
                                                        TouchArea {
                                                            mouse-cursor: pointer;
                                                            clicked => { save-card-vocab(tm.term, tm.translation, "", "", tm.note, is-zh ? "文献翻译" : "Literature"); }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // ---- Independent Follow-up Q&A thread (same-level tab, never buried below!) ----
                                if lit-sub-tab == 1 && lit-followups.length > 0: VerticalLayout {
                                    spacing: 8px;
                                    for item in lit-followups: Rectangle {
                                        border-radius: 10px;
                                        background: item.is-user ? c-accent-soft : c-surface;
                                        border-width: item.is-user ? 0px : 1px;
                                        border-color: c-line-soft;
                                        VerticalLayout {
                                            padding: 10px; spacing: 4px;
                                            HorizontalLayout {
                                                alignment: space-between;
                                                Text {
                                                    text: item.is-user ? (is-zh ? "你" : "You") : (item.meta != "" ? item.meta : "AI");
                                                    font-size: 11px;
                                                    font-weight: 600;
                                                    color: item.is-user ? c-accent-text : c-fg3;
                                                }
                                                if !item.is-user: Rectangle {
                                                    height: 18px; border-radius: 4px; background: fa-cp.has-hover ? c-hover : transparent;
                                                    HorizontalLayout {
                                                        padding-left: 5px; padding-right: 5px;
                                                        Text { text: is-zh ? "复制" : "Copy"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                                                    }
                                                    fa-cp := TouchArea { mouse-cursor: pointer; clicked => { copy-text(item.text); } }
                                                }
                                            }
                                            if item.is-user: Text {
                                                text: item.text;
                                                font-size: 12px; color: c-fg; wrap: word-wrap;
                                            }
                                            if !item.is-user: StyledText {
                                                text: item.rich;
                                                default-color: c-fg;
                                                default-font-size: 12px;
                                                default-font-family: "Microsoft YaHei UI";
                                                selectable: true;
                                                selection-background-color: c-accent;
                                                selection-foreground-color: c-on-accent;
                                                link-color: c-accent-text;
                                            }
                                        }
                                    }
                                }
                            }

                            // ==================== TAB 2: 英语批改 ====================
                            if active-tab == 2: VerticalLayout {
                                spacing: 8px;

                                Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 8px;
                                        Text { text: is-zh ? "中文原意" : "Source meaning (Chinese)"; font-size: 12px; font-weight: 500; color: c-fg3; }
                                        Rectangle {
                                            height: max(48px, pzh-sz.preferred-height + 22px);
                                            border-radius: 6px; background: c-sunken; clip: true;
                                            pzh-sz := Text {
                                                x: 8px; y: 8px; width: parent.width - 16px;
                                                text: root.prac-source-zh + (root.prac-source-zh == "" ? "" : " ");
                                                font-size: 12px; wrap: word-wrap; visible: false;
                                            }
                                            prac-zh-ti := TextInput {
                                                x: 8px; y: 8px; width: parent.width - 16px; height: parent.height - 16px;
                                                text <=> root.prac-source-zh;
                                                font-size: 12px; color: c-fg; wrap: word-wrap; single-line: false;
                                                selection-background-color: c-accent;
                                                selection-foreground-color: c-on-accent;
                                            }
                                            if prac-source-zh == "" && !prac-zh-ti.has-focus: Text {
                                                x: 8px; y: 8px; width: parent.width - 16px;
                                                text: is-zh ? "例如：这项改动显著降低了空闲内存开销。" : "e.g. This change significantly reduced idle memory overhead.";
                                                font-size: 12px; color: c-fg4; wrap: word-wrap;
                                            }
                                        }
                                        Text { text: is-zh ? "你写的英文" : "Your English draft"; font-size: 12px; font-weight: 500; color: c-fg3; }
                                        Rectangle {
                                            height: max(58px, pen-sz.preferred-height + 22px);
                                            border-radius: 6px; background: c-sunken; clip: true;
                                            pen-sz := Text {
                                                x: 8px; y: 8px; width: parent.width - 16px;
                                                text: root.prac-user-en + (root.prac-user-en == "" ? "" : " ");
                                                font-size: 13px; wrap: word-wrap; visible: false;
                                            }
                                            prac-en-ti := TextInput {
                                                x: 8px; y: 8px; width: parent.width - 16px; height: parent.height - 16px;
                                                text <=> root.prac-user-en;
                                                font-size: 13px; color: c-fg; wrap: word-wrap; single-line: false;
                                                selection-background-color: c-accent;
                                                selection-foreground-color: c-on-accent;
                                            }
                                            if prac-user-en == "" && !prac-en-ti.has-focus: Text {
                                                x: 8px; y: 8px; width: parent.width - 16px;
                                                text: is-zh ? "例如：This change made idle memory drop down very much." : "e.g. This change made idle memory drop down very much.";
                                                font-size: 12px; color: c-fg4; wrap: word-wrap;
                                            }
                                        }
                                        HorizontalLayout {
                                            alignment: space-between;
                                            Text { text: prac-meta; font-size: 11px; color: c-fg4; vertical-alignment: center; }
                                            Rectangle {
                                                height: 26px; border-radius: 6px;
                                                background: prac-loading ? c-sunken : c-accent;
                                                HorizontalLayout {
                                                    padding-left: 14px; padding-right: 14px;
                                                    Text {
                                                        text: prac-loading ? (is-zh ? "批改中…" : "Checking…") : (is-zh ? "检查表达" : "Check");
                                                        font-size: 12px; font-weight: 500;
                                                        color: prac-loading ? c-fg3 : c-on-accent;
                                                        vertical-alignment: center;
                                                    }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { if !prac-loading { run-practice(); } } }
                                            }
                                        }
                                    }
                                }

                                if prac-error != "": Rectangle {
                                    border-radius: 8px; background: c-del-bg;
                                    HorizontalLayout {
                                        padding: 10px;
                                        Text { text: prac-error; font-size: 12px; color: c-del-fg; wrap: word-wrap; }
                                    }
                                }

                                if prac-active-text == "" && !prac-loading && prac-error == "": Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 14px; spacing: 8px;
                                        Text { text: is-zh ? "对照原意逐词批改" : "Word-level expression check"; font-size: 13px; font-weight: 600; color: c-fg2; }
                                        HorizontalLayout {
                                            padding-top: 2px;
                                            alignment: start;
                                            Rectangle {
                                                height: 26px; border-radius: 6px;
                                                background: ex-ta.has-hover ? c-hover : c-raised;
                                                border-width: 1px; border-color: c-line;
                                                HorizontalLayout {
                                                    padding-left: 10px; padding-right: 10px;
                                                    Text { text: is-zh ? "填入示例试试" : "Try an example"; font-size: 12px; color: c-accent-text; font-weight: 500; vertical-alignment: center; }
                                                }
                                                ex-ta := TouchArea { mouse-cursor: pointer; clicked => { fill-practice-example(); } }
                                            }
                                        }
                                    }
                                }

                                if prac-active-text != "": Rectangle {
                                    border-radius: 10px; background: c-surface;
                                    border-width: 1px; border-color: c-line-soft;
                                    VerticalLayout {
                                        padding: 12px; spacing: 8px;

                                        HorizontalLayout {
                                            spacing: 4px;
                                            for lbl[i] in prac-ver-labels: Rectangle {
                                                height: 24px; border-radius: 6px;
                                                background: prac-ver-idx == i ? c-accent-soft : c-sunken;
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 8px;
                                                    Text {
                                                        text: lbl; font-size: 12px;
                                                        color: prac-ver-idx == i ? c-accent-text : c-fg2;
                                                        vertical-alignment: center;
                                                    }
                                                }
                                                TouchArea {
                                                    mouse-cursor: pointer;
                                                    clicked => { prac-ver-idx = i; prac-version-changed(i); }
                                                }
                                            }
                                        }

                                        // Diff preview strip (inline horizontal wrap approximated via clean segmented boxes)
                                        if prac-diff.length > 0: Rectangle {
                                            border-radius: 6px; background: c-sunken;
                                            VerticalLayout {
                                                padding: 8px; spacing: 4px;
                                                Text { text: is-zh ? "修改前后对照（红删 / 绿增）" : "Diff (red removed / green added)"; font-size: 11px; color: c-fg3; }
                                                Text {
                                                    text: (is-zh ? "改后：" : "Revised: ") + prac-active-text;
                                                    font-size: 13px; color: c-fg; wrap: word-wrap;
                                                }
                                                Rectangle {
                                                    height: 34px; clip: true;
                                                    ScrollView {
                                                        width: 100%; height: 100%;
                                                        vertical-scrollbar-policy: always-off;
                                                        horizontal-scrollbar-policy: as-needed;
                                                        HorizontalLayout {
                                                            spacing: 4px; alignment: start;
                                                            for tok in prac-diff: VerticalLayout {
                                                                alignment: start;
                                                                Rectangle {
                                                                    height: 20px; border-radius: 4px;
                                                                    background: tok.kind == 1 ? c-del-bg : c-add-bg;
                                                                    HorizontalLayout {
                                                                        padding-left: 5px; padding-right: 5px;
                                                                        Text {
                                                                            text: (tok.kind == 1 ? "− " : "+ ") + tok.text;
                                                                            font-size: 11px;
                                                                            color: tok.kind == 1 ? c-del-fg : c-add-fg;
                                                                            vertical-alignment: center;
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if prac-summary != "": Text {
                                            text: prac-summary;
                                            font-size: 12px; color: c-fg2; wrap: word-wrap;
                                        }

                                        for nt in prac-notes: Rectangle {
                                            border-radius: 6px; background: c-sunken;
                                            VerticalLayout {
                                                padding: 8px; spacing: 2px;
                                                if nt.issue != "": Text { text: nt.issue; font-size: 12px; font-weight: 600; color: c-fg; wrap: word-wrap; }
                                                if nt.reason != "": Text { text: nt.reason; font-size: 12px; color: c-fg2; wrap: word-wrap; }
                                            }
                                        }

                                        Rectangle { height: 1px; background: c-line-soft; }
                                        HorizontalLayout {
                                            alignment: space-between;
                                            Rectangle {
                                                height: 24px; border-radius: 6px; background: c-warn-soft;
                                                HorizontalLayout {
                                                    padding-left: 8px; padding-right: 8px;
                                                    Text { text: is-zh ? "收藏表达" : "Star expression"; font-size: 12px; color: c-warn-text; vertical-alignment: center; }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { save-star(prac-active-text, prac-source-zh, "", "", "", is-zh ? "英语批改" : "Practice"); } }
                                            }
                                            Rectangle {
                                                height: 24px; border-radius: 6px; background: c-accent;
                                                HorizontalLayout {
                                                    padding-left: 10px; padding-right: 10px;
                                                    Text { text: is-zh ? "复制改后句" : "Copy revision"; font-size: 12px; font-weight: 500; color: c-on-accent; vertical-alignment: center; }
                                                }
                                                TouchArea { mouse-cursor: pointer; clicked => { copy-text(prac-active-text); } }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        }
                    }

                    // ---- Compact Footer ----
                    Rectangle { height: 1px; background: c-line-soft; }
                    Rectangle {
                        height: 28px;
                        background: c-app;
                        HorizontalLayout {
                            padding-left: 12px; padding-right: 12px;
                            Text {
                                text: toast-text != "" ? toast-text : ((is-zh ? "Esc 关闭 · 自动复制：" : "Esc to close · Auto copy: ") + status-auto-copy);
                                font-size: 11px;
                                color: toast-text != "" ? c-accent-text : c-fg3;
                                vertical-alignment: center;
                                horizontal-stretch: 1;
                            }
                            HorizontalLayout {
                                spacing: 5px;
                                Rectangle { width: 6px; height: 6px; y: 11px; border-radius: 3px; background: c-success; }
                                Text { text: is-zh ? "代理跟随系统" : "System proxy"; font-size: 11px; color: c-fg3; vertical-alignment: center; }
                            }
                        }
                    }
                }

                // Crisp 1px outer frame overlay (does not shrink layout; hidden when maximized)
                Rectangle {
                    width: 100%; height: 100%;
                    border-width: is-maximized ? 0px : 1px;
                    border-color: c-line;
                    background: transparent;
                }
            }
        }
    }
}

const TARGET_CODES: &[&str] = &["auto", "zh-CN", "en", "ja", "ko", "fr", "de", "es", "ru"];

fn engine_display(id: &str, zh: bool) -> (&'static str, &'static str) {
    if zh {
        match id {
            "bing_dict" => ("Bing 词典", "免 Key"),
            "google" => ("Google 翻译", "代理"),
            "bing" => ("Bing 翻译", "免 Key"),
            "transmart" => ("腾讯 TransMart", "直连"),
            "yandex" => ("Yandex", "免 Key"),
            "ai" => ("AI 翻译", "复用配置"),
            _ => ("翻译", ""),
        }
    } else {
        match id {
            "bing_dict" => ("Bing Dict", "Keyless"),
            "google" => ("Google", "Proxy"),
            "bing" => ("Bing Translate", "Keyless"),
            "transmart" => ("TransMart", "Direct"),
            "yandex" => ("Yandex", "Keyless"),
            "ai" => ("AI Translate", "Configured"),
            _ => ("Translate", ""),
        }
    }
}

fn lang_display(code: &str, zh: bool) -> &'static str {
    if zh {
        match code {
            "zh-CN" | "zh" => "简体中文",
            "ja" => "日语",
            "ko" => "韩语",
            "fr" => "法语",
            "de" => "德语",
            "es" => "西班牙语",
            "ru" => "俄语",
            "en" => "英语",
            _ => "自动检测",
        }
    } else {
        match code {
            "zh-CN" | "zh" => "Chinese",
            "ja" => "Japanese",
            "ko" => "Korean",
            "fr" => "French",
            "de" => "German",
            "es" => "Spanish",
            "ru" => "Russian",
            "en" => "English",
            _ => "Auto",
        }
    }
}

fn auto_copy_display(code: &str, zh: bool) -> &'static str {
    if zh {
        match code {
            "source" => "原文",
            "target" => "译文",
            "both" => "原文 + 译文",
            _ => "关闭",
        }
    } else {
        match code {
            "source" => "Source",
            "target" => "Translation",
            "both" => "Source + Translation",
            _ => "Off",
        }
    }
}

fn apply_lang(ui: &PopupApp, st: &mut PopupState, zh: bool) {
    if st.zh != zh {
        ui.set_toast_text("".into());
    }
    st.zh = zh;
    ui.set_is_zh(zh);
    let tabs = if zh {
        vec!["翻译", "文献翻译", "英语批改"]
    } else {
        vec!["Translate", "Literature", "Practice"]
    };
    ui.set_tab_labels(ModelRc::from(Rc::new(VecModel::from(
        tabs.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
    let targets = if zh {
        vec!["自动互译", "简体中文", "英语", "日语", "韩语", "法语", "德语", "西班牙语", "俄语"]
    } else {
        vec!["Auto", "Chinese", "English", "Japanese", "Korean", "French", "German", "Spanish", "Russian"]
    };
    ui.set_target_labels(ModelRc::from(Rc::new(VecModel::from(
        targets.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
    let vers = if zh {
        vec!["修正版", "更自然", "更书面", "更简短"]
    } else {
        vec!["Corrected", "Natural", "Formal", "Concise"]
    };
    ui.set_prac_ver_labels(ModelRc::from(Rc::new(VecModel::from(
        vers.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))));
    ui.set_detected_lang(lang_display(&st.detected_code, zh).into());
    ui.set_status_auto_copy(auto_copy_display(&st.auto_copy_code, zh).into());
    for c in &mut st.cards {
        let (name, tag) = engine_display(c.id.as_str(), zh);
        c.name = name.into();
        c.tag = tag.into();
    }
    push_cards(ui, &st.cards);
}

#[derive(Clone, Default)]
struct CardEntry {
    id: String,
    name: String,
    tag: String,
    ms: String,
    loading: bool,
    ok: bool,
    skipped: bool,
    deferred: bool,
    error: String,
    text: String,
    headline: String,
    phonetics: String,
    defs_text: String,
    defs: Vec<(String, String, String)>,
    inflections: String,
    examples_text: String,
    examples: Vec<String>,
    collapsed: bool,
}

struct PopupState {
    zh: bool,
    detected_code: String,
    auto_copy_code: String,
    cards: Vec<CardEntry>,
    followups: Vec<FollowUpItem>,
    pinned: bool,
    prac_versions: [String; 4],
    raw_source: String,
    merged_source: String,
}

fn strip_markdown_plain(raw: &str) -> String {
    let mut out = Vec::new();
    for line in raw.lines() {
        let mut s = line.trim_end().to_string();
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let h = rest.trim_start_matches('#').trim_start();
            s = h.to_string();
        } else if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            s = format!("• {rest}");
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            s = rest.to_string();
        } else if trimmed.starts_with("```") {
            continue;
        }
        let cleaned = s.replace("**", "").replace("__", "").replace('`', "");
        out.push(cleaned);
    }
    out.join("\n")
}

/// Normalize LLM Markdown output so Slint 1.19 `StyledText::from_markdown` (pulldown-cmark)
/// renders bold spans, bullet lists, and inline code cleanly with zero raw `**` markers.
fn normalize_followup_markdown(raw: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut prev_was_non_list_text = false;
    for raw_line in raw.replace("\r\n", "\n").lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            out.push(format!("`{}`", raw_line.replace('`', "'")));
            prev_was_non_list_text = true;
            continue;
        }
        if trimmed.is_empty() {
            out.push(String::new());
            prev_was_non_list_text = false;
            continue;
        }
        let is_list = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || (trimmed.chars().take_while(|c| c.is_ascii_digit()).count() > 0
                && trimmed.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(". "));
        if is_list && prev_was_non_list_text {
            out.push(String::new());
        }
        let line = if let Some(rest) = trimmed.strip_prefix('#') {
            let h = rest.trim_start_matches('#').trim();
            if h.is_empty() {
                String::new()
            } else {
                format!("**{}**", h.replace("**", ""))
            }
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            rest.to_string()
        } else {
            raw_line.trim_end().to_string()
        };
        // Neutralize spaces right inside ** ... ** (e.g. `**foo **` -> `**foo**`) so CommonMark closes properly.
        let fixed = fix_bold_markers(&line);
        out.push(fixed);
        prev_was_non_list_text = !is_list && !trimmed.starts_with('#');
    }
    out.join("\n")
}

fn fix_bold_markers(line: &str) -> String {
    // Split on "**" and trim inner leading/trailing spaces on bold spans only when balanced.
    let parts: Vec<&str> = line.split("**").collect();
    if parts.len() >= 3 && parts.len() % 2 == 1 {
        let mut res = String::with_capacity(line.len());
        for (i, p) in parts.iter().enumerate() {
            if i % 2 == 1 {
                let inner = p.trim();
                if !inner.is_empty() {
                    let lead_ws = if p.starts_with(' ') { " " } else { "" };
                    let trail_ws = if p.ends_with(' ') { " " } else { "" };
                    // Insert zero-width space only when punctuation precedes opening ** or follows closing ** without whitespace?
                    // pulldown-cmark handles CJK + punctuation fine when no stray space is inside **.
                    res.push_str(lead_ws);
                    res.push_str("**");
                    res.push_str(inner);
                    res.push_str("**");
                    res.push_str(trail_ws);
                } else {
                    res.push_str(p);
                }
            } else {
                res.push_str(p);
            }
        }
        return res;
    }
    line.to_string()
}

fn render_followup_rich(raw: &str) -> slint::StyledText {
    let norm = normalize_followup_markdown(raw);
    match slint::StyledText::from_markdown(&norm) {
        Ok(st) => {
            // If CommonMark left literal "**" inside any paragraph (e.g. CJK+ASCII flanking quirk),
            // cleanly fall back to stripped plain text so raw asterisks never appear.
            let joined = format!("{st:?}");
            if joined.contains("**") {
                slint::StyledText::from_plain_text(&strip_markdown_plain(raw))
            } else {
                st
            }
        }
        Err(_) => slint::StyledText::from_plain_text(&strip_markdown_plain(raw)),
    }
}

fn build_card_defs(arr: &[Value]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for d in arr {
        let pos = d.get("pos").and_then(Value::as_str).unwrap_or("").trim();
        let raw_m = d.get("meaning").and_then(Value::as_str).unwrap_or("").trim();
        if raw_m.is_empty() {
            continue;
        }
        let parts: Vec<&str> = raw_m
            .split(['；', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let primary = parts.first().copied().unwrap_or(raw_m);
        let extra = if parts.len() > 1 {
            parts[1..].join("；")
        } else {
            String::new()
        };
        out.push((pos.to_string(), primary.to_string(), extra));
    }
    out
}

fn send_host(v: Value) {
    if let Ok(mut s) = serde_json::to_string(&v) {
        s.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(s.as_bytes()).and_then(|_| out.flush());
    }
}

fn push_cards(ui: &PopupApp, cards: &[CardEntry]) {
    let ui_cards: Vec<EngineCardData> = cards
        .iter()
        .map(|c| EngineCardData {
            id: c.id.as_str().into(),
            name: c.name.as_str().into(),
            tag: c.tag.as_str().into(),
            ms: c.ms.as_str().into(),
            loading: c.loading,
            ok: c.ok,
            skipped: c.skipped,
            deferred: c.deferred,
            error: c.error.as_str().into(),
            text: c.text.as_str().into(),
            headline: c.headline.as_str().into(),
            phonetics: c.phonetics.as_str().into(),
            defs_text: c.defs_text.as_str().into(),
            defs: ModelRc::from(Rc::new(VecModel::from(
                c.defs
                    .iter()
                    .map(|(p, pr, ex)| CardDefRow {
                        pos: p.as_str().into(),
                        primary: pr.as_str().into(),
                        extra: ex.as_str().into(),
                    })
                    .collect::<Vec<_>>(),
            ))),
            inflections: c.inflections.as_str().into(),
            examples_text: c.examples_text.as_str().into(),
            examples: ModelRc::from(Rc::new(VecModel::from(
                c.examples.iter().map(|s| s.as_str().into()).collect::<Vec<_>>(),
            ))),
            collapsed: c.collapsed,
        })
        .collect();
    ui.set_cards(ModelRc::from(Rc::new(VecModel::from(ui_cards))));
}

fn show_toast(ui: &PopupApp, msg: &str) {
    ui.set_toast_text(msg.into());
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(1600), move || {
        if let Some(ui) = w.upgrade() {
            ui.set_toast_text("".into());
        }
    });
}

fn update_prac_diff(ui: &PopupApp, st: &PopupState, idx: usize) {
    let active = st.prac_versions.get(idx).cloned().unwrap_or_default();
    ui.set_prac_active_text(active.clone().into());
    let before = ui.get_prac_user_en().to_string();
    let spans: Vec<DiffTokenData> = word_diff(&before, &active)
        .into_iter()
        .filter(|s| !matches!(s, DiffSpan::Equal(_)))
        .take(12)
        .map(|s| match s {
            DiffSpan::Equal(t) => DiffTokenData { text: t.into(), kind: 0 },
            DiffSpan::Delete(t) => DiffTokenData { text: t.trim().into(), kind: 1 },
            DiffSpan::Insert(t) => DiffTokenData { text: t.trim().into(), kind: 2 },
        })
        .filter(|t| !t.text.is_empty())
        .collect();
    ui.set_prac_diff(ModelRc::from(Rc::new(VecModel::from(spans))));
}

pub fn run() -> Result<(), slint::PlatformError> {
    let init_zh = std::env::args()
        .find_map(|a| a.strip_prefix("--lang=").map(str::to_string))
        .map(|l| l == "zh-CN" || l == "zh")
        .unwrap_or_else(|| translate_shared::i18n::system_lang() == "zh-CN");
    let ui = PopupApp::new()?;
    let st = Arc::new(Mutex::new(PopupState {
        zh: init_zh,
        detected_code: "auto".into(),
        auto_copy_code: "off".into(),
        cards: Vec::new(),
        followups: Vec::new(),
        pinned: true,
        prac_versions: [String::new(), String::new(), String::new(), String::new()],
        raw_source: String::new(),
        merged_source: String::new(),
    }));
    apply_lang(&ui, &mut st.lock(), init_zh);

    {
        let w = ui.as_weak();
        let ud = win_chrome::parse_user_data_arg();
        slint::Timer::single_shot(std::time::Duration::from_millis(25), move || {
            win_chrome::install_chrome_ex(win_chrome::ChromeOpts {
                key: "popup",
                btn_w_dp: 176.0,
                min_w_dp: 360,
                min_h_dp: 300,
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
            win_chrome::set_topmost(true);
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
            send_host(json!({"type": "setPinned", "pinned": g.pinned}));
        });
    }
    ui.on_open_vocab(|| send_host(json!({"type": "openVocab"})));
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
        let w = ui.as_weak();
        ui.on_target_changed(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let code = TARGET_CODES.get(idx as usize).copied().unwrap_or("auto");
            let text = ui.get_source_text().to_string();
            if !text.trim().is_empty() {
                send_host(json!({"type": "translate", "text": text, "target": code}));
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_merge_source_lines(move || {
            let Some(ui) = w.upgrade() else { return };
            let cur = ui.get_source_text().to_string();
            let mut g = st.lock();
            if !g.raw_source.is_empty() && cur == g.merged_source && g.raw_source != g.merged_source {
                let restored = g.raw_source.clone();
                ui.set_source_text(restored.into());
                let zh = g.zh;
                drop(g);
                show_toast(&ui, if zh { "已还原原始换行" } else { "Restored original lines" });
                return;
            }
            let merged = translate_shared::ocr_text::merge_ocr_lines(&cur);
            if merged == cur {
                let zh = g.zh;
                drop(g);
                show_toast(&ui, if zh { "当前文本无需合并换行" } else { "No line breaks to merge" });
                return;
            }
            g.raw_source = cur;
            g.merged_source = merged.clone();
            let zh = g.zh;
            drop(g);
            ui.set_source_text(merged.into());
            show_toast(&ui, if zh { "已合并换行" } else { "Merged line breaks" });
        });
    }
    ui.on_swap_target(|| {});
    {
        let w = ui.as_weak();
        ui.on_translate_clicked(move || {
            let Some(ui) = w.upgrade() else { return };
            let text = ui.get_source_text().to_string();
            let code = TARGET_CODES.get(ui.get_target_idx() as usize).copied().unwrap_or("auto");
            send_host(json!({"type": "translate", "text": text, "target": code}));
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_source_vocab(move || {
            let Some(ui) = w.upgrade() else { return };
            let src = ui.get_source_text().to_string();
            if src.trim().is_empty() {
                return;
            }
            let zh = st.lock().zh;
            let next = !ui.get_src_in_vocab();
            ui.set_src_in_vocab(next);
            let (tr, ph, ex, inf) = ui
                .get_cards()
                .iter()
                .find(|c| c.ok && !c.skipped && (!c.defs_text.is_empty() || !c.text.is_empty()))
                .map(|c| {
                    let tr_v = if !c.defs_text.is_empty() { c.defs_text.to_string() } else { c.text.to_string() };
                    (tr_v, c.phonetics.to_string(), c.examples_text.to_string(), c.inflections.to_string())
                })
                .unwrap_or_default();
            send_host(json!({
                "type": "vocabSetFlags",
                "source": src,
                "translation": tr,
                "phonetic": ph,
                "examples": ex,
                "exchange": inf,
                "inVocab": next,
                "sourceTag": if zh { "弹窗翻译" } else { "Popup" }
            }));
            show_toast(
                &ui,
                if zh {
                    if next { "已加入生词本" } else { "已移出生词本" }
                } else if next {
                    "Added to vocabulary"
                } else {
                    "Removed from vocabulary"
                },
            );
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_source_star(move || {
            let Some(ui) = w.upgrade() else { return };
            let src = ui.get_source_text().to_string();
            if src.trim().is_empty() {
                return;
            }
            let zh = st.lock().zh;
            let next = !ui.get_src_starred();
            ui.set_src_starred(next);
            let (tr, ph, ex, inf) = ui
                .get_cards()
                .iter()
                .find(|c| c.ok && !c.skipped && (!c.defs_text.is_empty() || !c.text.is_empty()))
                .map(|c| {
                    let tr_v = if !c.defs_text.is_empty() { c.defs_text.to_string() } else { c.text.to_string() };
                    (tr_v, c.phonetics.to_string(), c.examples_text.to_string(), c.inflections.to_string())
                })
                .unwrap_or_default();
            send_host(json!({
                "type": "vocabSetFlags",
                "source": src,
                "translation": tr,
                "phonetic": ph,
                "examples": ex,
                "exchange": inf,
                "starred": next,
                "sourceTag": if zh { "弹窗翻译" } else { "Popup" }
            }));
            show_toast(
                &ui,
                if zh {
                    if next { "已收藏" } else { "已取消收藏" }
                } else if next {
                    "Starred"
                } else {
                    "Unstarred"
                },
            );
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_copy_text(move |txt| {
            send_host(json!({"type": "copy", "text": txt.as_str()}));
            if let Some(ui) = w.upgrade() {
                let zh = st.lock().zh;
                show_toast(&ui, if zh { "已复制" } else { "Copied" });
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_save_card_vocab(move |src, tr, ph, ex, inf, tag| {
            if src.trim().is_empty() {
                return;
            }
            send_host(json!({
                "type": "vocabUpsert",
                "source": src.as_str(),
                "translation": tr.as_str(),
                "phonetic": ph.as_str(),
                "examples": ex.as_str(),
                "exchange": inf.as_str(),
                "sourceTag": tag.as_str(),
                "inVocab": true
            }));
            if let Some(ui) = w.upgrade() {
                let zh = st.lock().zh;
                show_toast(&ui, if zh { "已存入生词本" } else { "Saved to vocabulary" });
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_save_star(move |src, tr, ph, ex, inf, tag| {
            if src.trim().is_empty() {
                return;
            }
            send_host(json!({
                "type": "vocabUpsert",
                "source": src.as_str(),
                "translation": tr.as_str(),
                "phonetic": ph.as_str(),
                "examples": ex.as_str(),
                "exchange": inf.as_str(),
                "sourceTag": tag.as_str(),
                "starred": true
            }));
            if let Some(ui) = w.upgrade() {
                let zh = st.lock().zh;
                show_toast(&ui, if zh { "已加入收藏" } else { "Added to stars" });
            }
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_toggle_card_collapse(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if let Some(c) = g.cards.get_mut(idx as usize) {
                c.collapsed = !c.collapsed;
            }
            push_cards(&ui, &g.cards);
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_translate_ai_card(move || {
            let Some(ui) = w.upgrade() else { return };
            let text = ui.get_source_text().to_string();
            if text.trim().is_empty() {
                return;
            }
            let code = TARGET_CODES.get(ui.get_target_idx() as usize).copied().unwrap_or("auto");
            {
                let mut g = st.lock();
                if let Some(c) = g.cards.iter_mut().find(|c| c.id == "ai") {
                    c.loading = true;
                    c.deferred = false;
                    c.error = "".into();
                }
                push_cards(&ui, &g.cards);
            }
            send_host(json!({"type": "translateAi", "text": text, "target": code}));
        });
    }
    {
        let w = ui.as_weak();
        ui.on_run_literature(move || {
            let Some(ui) = w.upgrade() else { return };
            let text = ui.get_source_text().to_string();
            if text.trim().is_empty() {
                return;
            }
            ui.set_lit_loading(true);
            ui.set_lit_error("".into());
            send_host(json!({"type": "literature", "text": text, "style": "academic"}));
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_ask_literature_followup(move || {
            let Some(ui) = w.upgrade() else { return };
            let q = ui.get_lit_question().trim().to_string();
            if q.is_empty() {
                return;
            }
            let source = ui.get_source_text().to_string();
            let translation = ui.get_lit_translation().to_string();
            let mut g = st.lock();
            if source.trim().is_empty() && translation.trim().is_empty() {
                ui.set_lit_ask_error(
                    if g.zh { "请先在上方粘贴文献原文。" } else { "Paste the source passage above first." }.into(),
                );
                return;
            }
            let history: Vec<Value> = g
                .followups
                .iter()
                .map(|it| json!({"role": if it.is_user { "user" } else { "assistant" }, "text": it.text.as_str()}))
                .collect();
            g.followups.push(FollowUpItem {
                is_user: true,
                text: q.clone().into(),
                rich: slint::StyledText::default(),
                meta: "".into(),
            });
            ui.set_lit_followups(ModelRc::from(Rc::new(VecModel::from(g.followups.clone()))));
            ui.set_lit_question("".into());
            ui.set_lit_ask_error("".into());
            ui.set_lit_ask_loading(true);
            drop(g);
            send_host(json!({
                "type": "literatureFollowUp",
                "source": source,
                "translation": translation,
                "history": history,
                "question": q,
            }));
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_clear_literature_followup(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            g.followups.clear();
            ui.set_lit_followups(ModelRc::from(Rc::new(VecModel::from(Vec::<FollowUpItem>::new()))));
            ui.set_lit_ask_error("".into());
        });
    }
    {
        let w = ui.as_weak();
        ui.on_fill_practice_example(move || {
            let Some(ui) = w.upgrade() else { return };
            ui.set_prac_source_zh("这项改动显著降低了空闲时的内存开销。".into());
            ui.set_prac_user_en("This change made idle memory drop down very much.".into());
            ui.set_prac_error("".into());
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_run_practice(move || {
            let Some(ui) = w.upgrade() else { return };
            let zh = ui.get_prac_source_zh().to_string();
            let en = ui.get_prac_user_en().to_string();
            if zh.trim().is_empty() || en.trim().is_empty() {
                let ui_zh = st.lock().zh;
                ui.set_prac_error(
                    if ui_zh {
                        "请先填写中文原意和你写的英文。"
                    } else {
                        "Enter both the source meaning and your English draft."
                    }
                    .into(),
                );
                return;
            }
            ui.set_prac_loading(true);
            ui.set_prac_error("".into());
            send_host(json!({"type": "practice", "sourceZh": zh, "userEn": en}));
        });
    }
    {
        let st = st.clone();
        let w = ui.as_weak();
        ui.on_prac_version_changed(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let g = st.lock();
            update_prac_diff(&ui, &g, idx.clamp(0, 3) as usize);
        });
    }

    // IPC reader thread
    send_host(json!({"type": "ready"}));
    {
        let st = st.clone();
        let w = ui.as_weak();
        std::thread::spawn(move || {
            for line in BufReader::new(std::io::stdin().lock()).lines().map_while(Result::ok) {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(t) else {
                    continue;
                };
                let st2 = st.clone();
                let w2 = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w2.upgrade() else { return };
                    match v.get("type").and_then(Value::as_str).unwrap_or("") {
                        "init" => {
                            if let Some(d) = v.get("dark").and_then(Value::as_bool) {
                                ui.set_is_dark(d);
                            }
                            if let Some(p) = v.get("pinned").and_then(Value::as_bool) {
                                st2.lock().pinned = p;
                                ui.set_pinned(p);
                                win_chrome::set_topmost(p);
                            }
                            if let Some(ac) = v.get("autoCopy").and_then(Value::as_str) {
                                st2.lock().auto_copy_code = ac.to_string();
                            }
                            let zh = v
                                .get("lang")
                                .and_then(Value::as_str)
                                .map(|l| l == "zh-CN" || l == "zh")
                                .unwrap_or_else(|| st2.lock().zh);
                            apply_lang(&ui, &mut st2.lock(), zh);
                            if let Some(src) = v.get("text").and_then(Value::as_str) {
                                let raw = v.get("rawText").and_then(Value::as_str).unwrap_or(src);
                                let mut g = st2.lock();
                                g.raw_source = raw.to_string();
                                g.merged_source = translate_shared::ocr_text::merge_ocr_lines(raw);
                                ui.set_source_text(src.into());
                                ui.set_active_tab(0);
                            }
                            if let Some(tab) = v.get("tab").and_then(Value::as_i64) {
                                ui.set_active_tab(tab as i32);
                            }
                            win_chrome::focus();
                        }
                        "focus" => {
                            if let Some(d) = v.get("dark").and_then(Value::as_bool) {
                                ui.set_is_dark(d);
                            }
                            if let Some(ac) = v.get("autoCopy").and_then(Value::as_str) {
                                st2.lock().auto_copy_code = ac.to_string();
                            }
                            if let Some(l) = v.get("lang").and_then(Value::as_str) {
                                let zh = l == "zh-CN" || l == "zh";
                                apply_lang(&ui, &mut st2.lock(), zh);
                            }
                            if let Some(src) = v.get("text").and_then(Value::as_str) {
                                let raw = v.get("rawText").and_then(Value::as_str).unwrap_or(src);
                                let mut g = st2.lock();
                                g.raw_source = raw.to_string();
                                g.merged_source = translate_shared::ocr_text::merge_ocr_lines(raw);
                                ui.set_source_text(src.into());
                                ui.set_active_tab(0);
                            }
                            win_chrome::focus();
                        }
                        "setLang" => {
                            if let Some(l) = v.get("lang").and_then(Value::as_str) {
                                let zh = l == "zh-CN" || l == "zh";
                                apply_lang(&ui, &mut st2.lock(), zh);
                            }
                        }
                        "sourceFlags" => {
                            ui.set_src_in_vocab(v.get("inVocab").and_then(Value::as_bool).unwrap_or(false));
                            ui.set_src_starred(v.get("starred").and_then(Value::as_bool).unwrap_or(false));
                        }
                        "translateBegin" => {
                            let zh = st2.lock().zh;
                            if let Some(dl) = v.get("detected").and_then(Value::as_str) {
                                st2.lock().detected_code = dl.to_string();
                                ui.set_detected_lang(lang_display(dl, zh).into());
                            }
                            let engines: Vec<String> = v
                                .get("engines")
                                .and_then(Value::as_array)
                                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                                .unwrap_or_default();
                            let cards: Vec<CardEntry> = engines
                                .iter()
                                .map(|id| {
                                    let (name, tag) = engine_display(id, zh);
                                    CardEntry {
                                        id: id.clone(),
                                        name: name.to_string(),
                                        tag: tag.to_string(),
                                        loading: true,
                                        ..Default::default()
                                    }
                                })
                                .collect();
                            let mut g = st2.lock();
                            g.cards = cards;
                            push_cards(&ui, &g.cards);
                        }
                        "engineResult" => {
                            let id = v.get("engine").and_then(Value::as_str).unwrap_or("");
                            let mut g = st2.lock();
                            if let Some(c) = g.cards.iter_mut().find(|c| c.id == id) {
                                c.loading = false;
                                c.ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                                c.skipped = v.get("skipped").and_then(Value::as_bool).unwrap_or(false);
                                c.deferred = v.get("deferred").and_then(Value::as_bool).unwrap_or(false);
                                c.ms = format!("{} ms", v.get("ms").and_then(Value::as_u64).unwrap_or(0)).into();
                                c.error = v.get("error").and_then(Value::as_str).unwrap_or("").into();
                                c.text = v.get("text").and_then(Value::as_str).unwrap_or("").into();
                                c.phonetics = v
                                    .get("phonetics")
                                    .and_then(Value::as_array)
                                    .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("  "))
                                    .unwrap_or_default()
                                    .into();
                                let def_rows = v
                                    .get("defs")
                                    .and_then(Value::as_array)
                                    .map(|a| build_card_defs(a))
                                    .unwrap_or_default();
                                let dict_enriched = v.get("dictEnriched").and_then(Value::as_bool).unwrap_or(false);
                                let raw_text = c.text.trim().to_string();
                                let first_primary = def_rows
                                    .first()
                                    .map(|r| r.1.trim().to_string())
                                    .unwrap_or_default();
                                c.headline = if dict_enriched
                                    && !raw_text.is_empty()
                                    && !def_rows.is_empty()
                                    && !raw_text.eq_ignore_ascii_case(&first_primary)
                                {
                                    raw_text
                                } else {
                                    String::new()
                                };
                                c.defs = def_rows;
                                c.defs_text = v
                                    .get("defs")
                                    .and_then(Value::as_array)
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|d| {
                                                let pos = d.get("pos").and_then(Value::as_str).unwrap_or("");
                                                let m = d.get("meaning").and_then(Value::as_str).unwrap_or("");
                                                if pos.is_empty() { Some(m.to_string()) } else { Some(format!("{pos} {m}")) }
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    })
                                    .unwrap_or_default();
                                c.inflections = v.get("inflections").and_then(Value::as_str).unwrap_or("").to_string();
                                let ex_vec: Vec<String> = v
                                    .get("examples")
                                    .and_then(Value::as_array)
                                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                                    .unwrap_or_default();
                                c.examples_text = ex_vec.join("\n");
                                c.examples = ex_vec;
                                if c.skipped {
                                    c.collapsed = true;
                                }
                            }
                            push_cards(&ui, &g.cards);
                        }
                        "literatureResult" => {
                            ui.set_lit_loading(false);
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            if ok {
                                ui.set_lit_error("".into());
                                ui.set_lit_translation(v.get("translation").and_then(Value::as_str).unwrap_or("").into());
                                let model = v.get("model").and_then(Value::as_str).unwrap_or("");
                                let ms = v.get("ms").and_then(Value::as_u64).unwrap_or(0);
                                ui.set_lit_meta(format!("{model} · {ms} ms").into());
                                let terms: Vec<TermCardData> = v
                                    .get("terms")
                                    .and_then(Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .map(|x| TermCardData {
                                                term: x.get("term").and_then(Value::as_str).unwrap_or("").into(),
                                                translation: x.get("translation").and_then(Value::as_str).unwrap_or("").into(),
                                                note: x.get("note").and_then(Value::as_str).unwrap_or("").into(),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                ui.set_lit_terms(ModelRc::from(Rc::new(VecModel::from(terms))));
                            } else {
                                let zh = st2.lock().zh;
                                ui.set_lit_error(v.get("error").and_then(Value::as_str).unwrap_or(if zh { "文献翻译失败" } else { "Literature translation failed" }).into());
                            }
                        }
                        "literatureFollowUpResult" => {
                            ui.set_lit_ask_loading(false);
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            if ok {
                                let ans = v.get("answer").and_then(Value::as_str).unwrap_or("").to_string();
                                let model = v.get("model").and_then(Value::as_str).unwrap_or("AI");
                                let ms = v.get("ms").and_then(Value::as_u64).unwrap_or(0);
                                let mut g = st2.lock();
                                g.followups.push(FollowUpItem {
                                    is_user: false,
                                    text: strip_markdown_plain(&ans).into(),
                                    rich: render_followup_rich(&ans),
                                    meta: format!("{model} · {ms} ms").into(),
                                });
                                ui.set_lit_followups(ModelRc::from(Rc::new(VecModel::from(g.followups.clone()))));
                                ui.set_lit_ask_error("".into());
                            } else {
                                let zh = st2.lock().zh;
                                ui.set_lit_ask_error(
                                    v.get("error")
                                        .and_then(Value::as_str)
                                        .unwrap_or(if zh { "追问失败" } else { "Follow-up failed" })
                                        .into(),
                                );
                            }
                        }
                        "practiceResult" => {
                            ui.set_prac_loading(false);
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            if ok {
                                ui.set_prac_error("".into());
                                let model = v.get("model").and_then(Value::as_str).unwrap_or("");
                                let ms = v.get("ms").and_then(Value::as_u64).unwrap_or(0);
                                ui.set_prac_meta(format!("{model} · {ms} ms").into());
                                ui.set_prac_summary(v.get("summary").and_then(Value::as_str).unwrap_or("").into());
                                let notes: Vec<PracticeNoteData> = v
                                    .get("notes")
                                    .and_then(Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .map(|x| PracticeNoteData {
                                                issue: x.get("issue").and_then(Value::as_str).unwrap_or("").into(),
                                                reason: x.get("reason").and_then(Value::as_str).unwrap_or("").into(),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                ui.set_prac_notes(ModelRc::from(Rc::new(VecModel::from(notes))));
                                let mut g = st2.lock();
                                g.prac_versions = [
                                    v.get("corrected").and_then(Value::as_str).unwrap_or("").into(),
                                    v.get("natural").and_then(Value::as_str).unwrap_or("").into(),
                                    v.get("formal").and_then(Value::as_str).unwrap_or("").into(),
                                    v.get("concise").and_then(Value::as_str).unwrap_or("").into(),
                                ];
                                ui.set_prac_ver_idx(0);
                                update_prac_diff(&ui, &g, 0);
                            } else {
                                let zh = st2.lock().zh;
                                ui.set_prac_error(v.get("error").and_then(Value::as_str).unwrap_or(if zh { "批改失败" } else { "Practice check failed" }).into());
                            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn followup_markdown_renders_without_raw_asterisks() {
        let sample = "这里的“解决的问题”可理解为 **BDTF (电池退化轨迹预测) 所针对的核心任务/问题**，而不是电池制造。\n\n原文给出的定位是：\n\n- **任务**: 从电池寿命起点（BOL）到寿命终点（EOL）预测 SOH。\n- **输入条件**: 依据**早期运行数据**进行预测。\n\n### 小结\n较准确的说法是：**BDTF 解决的是轨迹预测问题。** 原文并未列清单。";
        let norm = normalize_followup_markdown(sample);
        assert!(!norm.contains("###"));
        let st = render_followup_rich(sample);
        let dbg = format!("{st:?}");
        assert!(!dbg.contains("**"), "raw ** leaked: {dbg}");
        assert!(!dbg.contains("###"), "raw ### leaked: {dbg}");
        let plain = strip_markdown_plain(sample);
        assert!(plain.contains("• 任务:"));
        assert!(!plain.contains("**"));
    }

    #[test]
    fn builds_pot_style_card_def_rows() {
        let arr = vec![
            json!({"pos": "adj.", "meaning": "凭经验的；以观察或实验为依据的; 经验主义的"}),
            json!({"pos": "", "meaning": "实证的"}),
        ];
        let rows = build_card_defs(&arr);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "adj.");
        assert_eq!(rows[0].1, "凭经验的");
        assert_eq!(rows[0].2, "以观察或实验为依据的；经验主义的");
        assert_eq!(rows[1].0, "");
        assert_eq!(rows[1].1, "实证的");
        assert_eq!(rows[1].2, "");
    }
}
