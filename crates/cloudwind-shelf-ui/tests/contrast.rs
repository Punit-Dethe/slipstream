//! Every text and icon colour of the Shelf against what is really painted behind it:
//! 4.5:1 for text, 3:1 for icons, large text and the marks that show a state.
//! `cargo test --test contrast -- --nocapture` prints the pairs that fall short.

use std::rc::Rc;

use cloudwind_shelf_core::{CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL};
use cloudwind_shelf_ui::{
    adapter::category_pill_colors_for_theme,
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, WindowAdapter,
        },
        Color, ComponentHandle,
    },
    ShelfTheme, ShelfWindow, Theme,
};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

type Rgb = [f64; 3];

fn over(below: Rgb, paint: Color) -> Rgb {
    let a = f64::from(paint.alpha()) / 255.0;
    let c = [paint.red(), paint.green(), paint.blue()].map(f64::from);
    std::array::from_fn(|i| c[i] * a + below[i] * (1.0 - a))
}

fn luminance(c: Rgb) -> f64 {
    let lin = c.map(|v| {
        let v = v / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
}

fn ratio(ink: Color, layers: &[Color]) -> f64 {
    let ground = layers.iter().fold([0.0; 3], |below, l| over(below, *l));
    let (a, b) = (luminance(over(ground, ink)), luminance(ground));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

const TEXT: f64 = 4.5;
const MARK: f64 = 3.0;

#[test]
fn text_and_icons_stand_out_from_what_is_behind_them() {
    let _ = slint::platform::set_platform(Box::new(Headless));
    let window = ShelfWindow::new().expect("shelf");
    let t = window.global::<Theme>();
    let mut short = Vec::new();
    let mut checked = 0;

    for (theme, variant, tones) in [
        ("light", ShelfTheme::Light, 0..1),
        ("dark", ShelfTheme::Dark, 0..4),
    ] {
        t.set_variant(variant);
        for tone in tones {
            t.set_card_tone(tone);
            t.set_shelf_bg_tone(tone);
            let mut check = |name: &str, ink: Color, layers: &[Color], needs: f64| {
                checked += 1;
                let got = ratio(ink, layers);
                if got < needs {
                    short.push(format!("{theme}/{tone} {name}: {got:.2} (needs {needs})"));
                }
            };

            let panel = t.get_panel_bg();
            let popup = t.get_popup_bg();
            let popup_hover = t.get_popup_hover();

            // On the panel itself, and on the chips that sit on it.
            check("ink on panel", t.get_ink(), &[panel], TEXT);
            check("ink-2 on panel", t.get_ink_2(), &[panel], TEXT);
            check(
                "search text hint",
                t.get_search_placeholder(),
                &[panel],
                TEXT,
            );
            check("search icon", t.get_search_icon(), &[panel], MARK);
            check(
                "chip text",
                t.get_chip_ink(),
                &[panel, t.get_chip_bg()],
                TEXT,
            );
            check(
                "chip text, hovered",
                t.get_chip_ink(),
                &[panel, t.get_chip_hover()],
                TEXT,
            );
            check(
                "filter count, active",
                t.get_chip_active_count(),
                &[panel, t.get_chip_active_bg()],
                TEXT,
            );
            check(
                "storage error",
                t.get_red(),
                &[panel, t.get_red_tint()],
                TEXT,
            );
            check(
                "storage warning",
                t.get_orange(),
                &[panel, t.get_orange_tint()],
                TEXT,
            );

            // Pills.
            for (state, bg) in [("", t.get_tab_bg()), (", hovered", t.get_tab_hover())] {
                check(
                    &format!("pill name{state}"),
                    t.get_tab_ink(),
                    &[panel, bg],
                    TEXT,
                );
                check(
                    &format!("pill count{state}"),
                    t.get_tab_count(),
                    &[panel, bg],
                    TEXT,
                );
                check(
                    &format!("pill icon{state}"),
                    t.get_tab_icon_ink(),
                    &[panel, bg],
                    MARK,
                );
            }
            let active = t.get_tab_active_bg();
            check("active pill name", t.get_tab_active_fg(), &[active], TEXT);
            check(
                "active pill count",
                t.get_tab_active_count(),
                &[active],
                TEXT,
            );
            for hex in CATEGORY_COLORS_MUTED
                .iter()
                .chain(CATEGORY_COLORS_TONAL.iter())
                .map(|p| p.hex)
                .chain(["#24323C"])
            {
                let (_, bg, hover, ink, count) =
                    category_pill_colors_for_theme(Some(hex), theme == "light");
                check(&format!("{hex} pill name"), ink, &[panel, bg], TEXT);
                check(&format!("{hex} pill count"), count, &[panel, bg], TEXT);
                check(
                    &format!("{hex} pill name, hovered"),
                    ink,
                    &[panel, hover],
                    TEXT,
                );
                check(
                    &format!("{hex} pill count, hovered"),
                    count,
                    &[panel, hover],
                    TEXT,
                );
            }

            // Menus and suggestions.
            for (state, layers) in [("", &[popup][..]), (", hovered", &[popup, popup_hover][..])] {
                check(&format!("menu row{state}"), t.get_ink(), layers, TEXT);
                check(
                    &format!("menu detail{state}"),
                    t.get_ink_detail(),
                    layers,
                    TEXT,
                );
                check(&format!("menu heading{state}"), t.get_ink_2(), layers, TEXT);
                check(
                    &format!("menu arrow{state}"),
                    t.get_ink_detail(),
                    layers,
                    MARK,
                );
                check(
                    &format!("menu check mark{state}"),
                    t.get_accent(),
                    layers,
                    MARK,
                );
                check(&format!("menu lock{state}"), t.get_orange(), layers, MARK);
            }
            check("menu delete", t.get_red(), &[popup], TEXT);
            check(
                "question, button",
                t.get_ink(),
                &[popup, t.get_toast_action_hover()],
                TEXT,
            );
            check(
                "question, red button, hovered",
                t.get_red_on_tint(),
                &[popup, t.get_red_tint_strong()],
                TEXT,
            );
            check(
                "menu delete, hovered",
                t.get_red(),
                &[popup, t.get_red_tint()],
                TEXT,
            );
            check("switch track, on", t.get_accent(), &[popup], MARK);
            check(
                "switch knob, off",
                t.get_ink_2(),
                &[popup, t.get_pill_chip_border()],
                MARK,
            );

            // Drag view and Quick Send.
            check(
                "drop hint",
                t.get_ink_detail(),
                &[panel, t.get_drop_zone_bg()],
                TEXT,
            );
            check("drop hint, no fill", t.get_ink_detail(), &[panel], TEXT);
            check(
                "Quick Send name",
                t.get_ink(),
                &[panel, t.get_send_tile_bg()],
                TEXT,
            );
            check(
                "Quick Send note",
                t.get_ink_detail(),
                &[panel, t.get_send_tile_bg()],
                TEXT,
            );
            check(
                "Quick Send name, ready to drop",
                t.get_send_tile_hot_ink(),
                &[panel, t.get_send_tile_hot_bg()],
                TEXT,
            );
            check(
                "Quick Send note, ready to drop",
                t.get_send_tile_hot_ink_2(),
                &[panel, t.get_send_tile_hot_bg()],
                TEXT,
            );
            check(
                "suggestion",
                t.get_ink(),
                &[popup],
                TEXT,
            );
            check(
                "suggestion, rest of the name",
                t.get_ink_2(),
                &[popup],
                TEXT,
            );
            check(
                "suggestion, kind and count",
                t.get_ink_detail(),
                &[popup],
                TEXT,
            );
            check(
                "suggestion, selected",
                t.get_ink(),
                &[popup, popup_hover],
                TEXT,
            );
            check(
                "suggestion, selected, the quiet parts",
                t.get_ink_2(),
                &[popup, popup_hover],
                TEXT,
            );
            check("device icon", t.get_ink(), &[panel, t.get_chip_bg()], MARK);
            check(
                "device icon, chosen",
                t.get_on_accent(),
                &[t.get_accent()],
                MARK,
            );
            check("device offline dot", t.get_ink_detail(), &[panel], MARK);
            check("device online dot", t.get_green(), &[panel], MARK);
            check(
                "send done",
                t.get_green(),
                &[panel, t.get_green_tint()],
                MARK,
            );
            check("send failed", t.get_red(), &[t.get_card_bg()], TEXT);

            // Notch.
            check(
                "notch queued",
                t.get_status_queued_dot(),
                &[panel, t.get_status_queued_bg()],
                MARK,
            );
            check(
                "notch error",
                t.get_status_error_fg(),
                &[panel, t.get_status_error_bg()],
                MARK,
            );
            check(
                "stack counter",
                t.get_stack_armed_ink(),
                &[panel, t.get_stack_armed_bg()],
                TEXT,
            );
            check(
                "stack button",
                t.get_stack_arm_ink(),
                &[t.get_stack_arm_bg()],
                TEXT,
            );

            // Toast.
            let toast = t.get_toast_bg();
            check("pill", t.get_toast_ink(), &[toast], TEXT);
            check("pill error", t.get_toast_error(), &[toast], TEXT);
            check("toast", t.get_toast_quiet(), &[panel], TEXT);
            check("toast icon", t.get_toast_icon(), &[panel], MARK);
            check("toast error", t.get_toast_error(), &[panel], TEXT);
            check(
                "toast action",
                t.get_toast_action(),
                &[panel, t.get_toast_action_bg()],
                TEXT,
            );
            check(
                "toast action, hovered",
                t.get_toast_action(),
                &[panel, t.get_toast_action_hover()],
                TEXT,
            );
            check(
                "toast action, pressed",
                t.get_toast_action(),
                &[panel, t.get_toast_action_pressed()],
                TEXT,
            );

            // Cards.
            for (state, bg) in [
                ("", t.get_card_bg()),
                (", hovered", t.get_card_hover_bg()),
            ] {
                check(&format!("card text{state}"), t.get_card_ink(), &[bg], TEXT);
                check(
                    &format!("card second line{state}"),
                    t.get_card_ink_2(),
                    &[bg],
                    TEXT,
                );
                check(&format!("card age{state}"), t.get_card_meta(), &[bg], TEXT);
                check(
                    &format!("card kind{state}"),
                    t.get_card_type_ink(),
                    &[bg],
                    TEXT,
                );
                check(
                    &format!("card address{state}"),
                    t.get_card_domain_ink(),
                    &[bg],
                    TEXT,
                );
                check(&format!("card link{state}"), t.get_link_ink(), &[bg], TEXT);
                check(
                    &format!("card rich link{state}"),
                    t.get_rich_link_ink(),
                    &[bg],
                    TEXT,
                );
                check(
                    &format!("card time running out{state}"),
                    t.get_card_meta_urgent(),
                    &[bg],
                    TEXT,
                );
                check(
                    &format!("card number{state}"),
                    t.get_card_hint_ink(),
                    &[bg, t.get_card_hint_bg()],
                    TEXT,
                );
                check(&format!("card star{state}"), t.get_star_off(), &[bg], MARK);
                check(
                    &format!("card button{state}"),
                    t.get_glass_btn_ink(),
                    &[bg, t.get_glass_btn_hover_top()],
                    MARK,
                );
                check(
                    &format!("selected ring{state}"),
                    t.get_card_selected_border(),
                    &[bg],
                    MARK,
                );
                check(
                    &format!("card focus ring{state}"),
                    t.get_card_focus_border(),
                    &[bg],
                    MARK,
                );
            }
            check(
                "selection number",
                t.get_on_selected(),
                &[t.get_card_selected_border()],
                TEXT,
            );
            check(
                "focus ring on panel",
                t.get_card_focus_border(),
                &[panel],
                MARK,
            );
            for (state, bg) in [
                ("", t.get_card_code_bg()),
                (", hovered", t.get_card_code_hover_bg()),
            ] {
                for (part, ink) in [
                    ("text", t.get_code_default()),
                    ("keyword", t.get_code_keyword()),
                    ("function", t.get_code_function()),
                    ("type", t.get_code_type()),
                    ("literal", t.get_code_literal()),
                    ("field", t.get_code_field()),
                    ("comment", t.get_code_comment()),
                ] {
                    check(&format!("code {part}{state}"), ink, &[bg], TEXT);
                }
            }

            // Preview.
            let sheet = [panel, t.get_ql_bg()];
            for (name, ink) in [
                ("preview text", t.get_ql_ink()),
                ("preview soft text", t.get_ql_ink_soft()),
                ("preview muted text", t.get_ql_ink_muted()),
                ("preview label", t.get_ql_ink_label()),
                ("preview field label", t.get_ql_ink_field_label()),
                ("preview address", t.get_ql_ink_domain()),
                ("preview details", t.get_ql_ink_meta()),
                ("preview link", t.get_ql_url_ink()),
                ("preview secret detail", t.get_ql_secret_detail()),
                ("preview secret timer", t.get_ql_secret_timer()),
                ("preview lock", t.get_ql_lock_ink()),
                ("preview second text", t.get_ink_2()),
            ] {
                check(name, ink, &sheet, TEXT);
                check(
                    &format!("{name} in a well"),
                    ink,
                    &[sheet[0], sheet[1], t.get_ql_well_bg()],
                    TEXT,
                );
            }
            let input = [sheet[0], sheet[1], t.get_ql_input_bg()];
            check(
                "preview empty field",
                t.get_ql_ink_placeholder(),
                &input,
                TEXT,
            );
            check(
                "preview empty body",
                t.get_ql_ink_placeholder(),
                &[sheet[0], sheet[1], t.get_ql_well_bg()],
                TEXT,
            );
            check(
                "preview button",
                t.get_ql_pill_ink(),
                &[sheet[0], sheet[1], t.get_ql_pill_bg()],
                TEXT,
            );
            check(
                "preview button, pressed",
                t.get_ql_pill_ink(),
                &[sheet[0], sheet[1], t.get_ql_pill_pressed()],
                TEXT,
            );
            check(
                "preview copied",
                t.get_ql_copied_check(),
                &[sheet[0], sheet[1], t.get_ql_pill_bg()],
                TEXT,
            );
            check(
                "preview Save",
                t.get_ql_save_fg(),
                &[sheet[0], sheet[1], t.get_ql_save_bg()],
                TEXT,
            );
            check(
                "preview Save, hovered",
                t.get_ql_save_fg(),
                &[sheet[0], sheet[1], t.get_ql_save_hover()],
                TEXT,
            );
            check(
                "preview Authenticate",
                t.get_ql_auth_fg(),
                &[sheet[0], sheet[1], t.get_ql_auth_bg()],
                TEXT,
            );
            check(
                "preview field with the cursor",
                t.get_ql_well_border_focus(),
                &input,
                MARK,
            );
        }
    }

    for line in &short {
        println!("{line}");
    }
    assert!(
        short.is_empty(),
        "{} of {checked} pairs fall short:\n{}",
        short.len(),
        short.join("\n")
    );
}
