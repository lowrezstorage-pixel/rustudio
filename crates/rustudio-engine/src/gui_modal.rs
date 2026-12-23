//! GuiButton.Modal: while a Modal button is shown, the game's mouse lock
//! (MouseBehavior LockCenter / LockCurrentPosition: first person, shift
//! lock) lets go of the cursor, unless the right mouse button is down
//! (Studio's API docs). UserInputService.MouseBehavior keeps the game's
//! value; only the effective lock changes (viewport.rs update_game_mouse).
//!
//! Studio (Studio, 2026-11-09 build):
//! - Studio: the PlayerGui walks its children (16-byte shared pointers
//!   at..), keeps the layer collectors and asks each.
//! - Studio: a layer collector answers false when it isn't Enabled
//!  ; otherwise true if any Modal button registered with it
//!   (..) is shown: with FFlagOnlyVisibleFramesAllowModal
//!   (Studio, on by default) by Studio(button, 0, 0, 1, 1), else
//!   by the button's own visibility.
//! - Studio: the button and its ancestors are visible,
//!   its layer collector exists and is Enabled, its absolute rect has an
//!   area, every GuiObject ancestor up to the collector with
//!  ClipsDescendants clips it and leaves some area, the
//!  collector's own clip too, and what's left lies on the screen.
//!
//! Here the GUI walk's layout (gui.rs `layout`, AbsolutePosition space) gives
//! the rects; an object the walk didn't lay out isn't drawn, so isn't shown.


use rbx_dom_weak::types::{Ref, Variant};

use rustudio_core::doc::{self, Document};
#[allow(unused_imports)]
use crate::gui::{GuiBox, GuiLayoutMap};

fn flag(d: &Document, r: Ref, name: &str, default: bool) -> bool {
    match d.prop(r, name) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

/// (min, max) corners of a laid-out object.
fn rect(layout: &GuiLayoutMap, r: Ref) -> Option<([f32; 2], [f32; 2])> {
    let b = layout.get(&r)?;
    Some((b.pos, [b.pos[0] + b.size[0], b.pos[1] + b.size[1]]))
}

fn clip(a: ([f32; 2], [f32; 2]), b: ([f32; 2], [f32; 2])) -> Option<([f32; 2], [f32; 2])> {
    let lo = [a.0[0].max(b.0[0]), a.0[1].max(b.0[1])];
    let hi = [a.1[0].min(b.1[0]), a.1[1].min(b.1[1])];
    (hi[0] - lo[0] > 0.0 && hi[1] - lo[1] > 0.0).then_some((lo, hi))
}

/// One Modal button under the layer collector `lc`, as Studio judges it.
fn shown(d: &Document, layout: &GuiLayoutMap, lc: Ref, button: Ref) -> bool {
    if !flag(d, button, "Visible", true) {
        return false;
    }
    let Some(mut area) = rect(layout, button).and_then(|r| clip(r, r)) else { return false };
    let mut p = d.dom.get_by_ref(button).map(|i| i.parent()).unwrap_or_else(Ref::none);
    while p != lc {
        let Some(inst) = d.dom.get_by_ref(p) else { return false };
        if doc::is_a(&inst.class, "GuiObject") {
            if !flag(d, p, "Visible", true) {
                return false;
            }
            if flag(d, p, "ClipsDescendants", false) {
                match rect(layout, p).and_then(|r| clip(area, r)) {
                    Some(a) => area = a,
                    None => return false,
                }
            }
        }
        p = inst.parent();
    }
    // The collector's own canvas is the screen it draws on.
    rect(layout, lc).and_then(|r| clip(area, r)).is_some()
}

/// Whether this layered GUI root contains a visible Modal button. Nested ScreenGuis
/// are separate roots and are checked separately by `modal_shown`.
fn layer_has_modal_button(d: &Document, layout: &GuiLayoutMap, screen: Ref) -> bool {
    let Some(root) = d.dom.get_by_ref(screen) else { return false };
    let mut stack: Vec<Ref> = root.children().to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = d.dom.get_by_ref(r) else { continue };
        // A nested ScreenGui has its own Enabled state and canvas. Do not let
        // a button in a disabled child root unlock the cursor via its parent.
        if inst.class == "ScreenGui" {
            continue;
        }
        if doc::is_a(&inst.class, "GuiButton")
            && matches!(inst.properties.get(&rbx_dom_weak::ustr("Modal")), Some(Variant::Bool(true)))
            && shown(d, layout, screen, r)
        {
            return true;
        }
        stack.extend(inst.children().iter().copied());
    }
    false
}

/// Search the ScreenGui/Folder structure used by the GUI renderer. Both
/// PlayerGui and CoreGui commonly wrap ScreenGuis in Folders (CoreGui's
/// RobloxGui folder is a notable example), so only checking direct children
/// of those containers misses real, visible Modal buttons.
fn container_has_modal_button(d: &Document, layout: &GuiLayoutMap, container: Ref) -> bool {
    let Some(root) = d.dom.get_by_ref(container) else { return false };
    let mut stack: Vec<Ref> = root.children().to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = d.dom.get_by_ref(r) else { continue };
        match inst.class.as_str() {
            "Folder" => stack.extend(inst.children().iter().copied()),
            "ScreenGui" => {
                if !flag(d, r, "Enabled", true) {
                    continue;
                }
                if layer_has_modal_button(d, layout, r) {
                    return true;
                }
                // Match gui_input.rs: a ScreenGui owns its direct nested
                // ScreenGui, Folder, and world-GUI roots; disabled roots prune
                // their own contents.
                for &child in inst.children() {
                    if matches!(
                        d.class_of(child).as_deref(),
                        Some("ScreenGui" | "Folder" | "BillboardGui" | "SurfaceGui")
                    ) {
                        stack.push(child);
                    }
                }
            }
            "BillboardGui" | "SurfaceGui" => {
                if flag(d, r, "Enabled", true) && layer_has_modal_button(d, layout, r) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether the LocalPlayer's PlayerGui or CoreGui shows a Modal GuiButton now.
pub fn modal_shown(d: &Document, layout: &GuiLayoutMap) -> bool {
    let root = d.dom.root_ref();
    let pg = d.find_child(root, "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
        Some(Variant::Ref(lp)) if d.exists(lp) => d.find_child(lp, "PlayerGui"),
        _ => None,
    });
    let cg = d.find_child(root, "CoreGui");
    [pg, cg]
        .into_iter()
        .flatten()
        .any(|container| container_has_modal_button(d, layout, container))
}

/// Whether a shown Modal button overrides MouseBehavior for this frame.
/// Roblox gives the right mouse button priority over the Modal override.
pub fn modal_overrides_mouse_lock(
    d: &Document,
    layout: &GuiLayoutMap,
    secondary_down: bool,
) -> bool {
    !secondary_down && modal_shown(d, layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn gb(pos: [f32; 2], size: [f32; 2]) -> GuiBox {
        GuiBox { pos, size, ..Default::default() }
    }

    /// Studio's rules: Enabled collector, the Visible chain, an area left
    /// after ClipsDescendants, on the collector's screen, Modal set.
    #[test]
    fn modal_buttons_are_found_through_folder_wrapped_screen_guis() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d.find_child(root, "Players").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("LocalPlayer"));
        d.dom.get_by_ref_mut(players).unwrap().properties.insert(
            rbx_dom_weak::ustr("LocalPlayer"),
            Variant::Ref(lp),
        );
        let pg = d.find_child(lp, "PlayerGui").unwrap_or_else(|| d.insert(lp, InstanceBuilder::new("PlayerGui")));
        let folder = d.insert(pg, InstanceBuilder::new("Folder").with_name("GameUI"));
        let sg = d.insert(folder, InstanceBuilder::new("ScreenGui").with_name("HUD"));
        let frame = d.insert(sg, InstanceBuilder::new("Frame").with_name("Dialog"));
        let button = d.insert(
            frame,
            InstanceBuilder::new("TextButton")
                .with_name("Confirm")
                .with_property("Modal", true),
        );
        let mut layout = GuiLayoutMap::default();
        layout.insert(sg, gb([0.0, 0.0], [800.0, 600.0]));
        layout.insert(frame, gb([40.0, 40.0], [300.0, 120.0]));
        layout.insert(button, gb([60.0, 60.0], [100.0, 30.0]));
        assert!(modal_shown(&d, &layout), "PlayerGui ScreenGui inside a Folder");

        let set = |d: &mut Document, r: Ref, k: &str, v: Variant| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(rbx_dom_weak::ustr(k), v);
        };
        set(&mut d, sg, "Enabled", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "a disabled nested ScreenGui must not unlock the cursor");
        set(&mut d, sg, "Enabled", Variant::Bool(true));
        set(&mut d, button, "Visible", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "a hidden button must not unlock the cursor");

        // CoreGui commonly puts its screen roots below RobloxGui/Folder.
        let core = d.find_child(root, "CoreGui").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui")));
        let roblox_gui = d.insert(core, InstanceBuilder::new("Folder").with_name("RobloxGui"));
        let core_sg = d.insert(roblox_gui, InstanceBuilder::new("ScreenGui").with_name("CoreMenu"));
        let core_button = d.insert(
            core_sg,
            InstanceBuilder::new("TextButton")
                .with_name("SettingsShield")
                .with_property("Modal", true),
        );
        set(&mut d, button, "Visible", Variant::Bool(false));
        layout.insert(core_sg, gb([0.0, 0.0], [800.0, 600.0]));
        layout.insert(core_button, gb([0.0, 0.0], [800.0, 600.0]));
        assert!(modal_shown(&d, &layout), "CoreGui ScreenGui inside RobloxGui folder");
    }

    #[test]
    fn modal_button_shown_as_studio_judges_it() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d.find_child(root, "Players").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("P"));
        d.dom.get_by_ref_mut(players).unwrap().properties.insert(rbx_dom_weak::ustr("LocalPlayer"), Variant::Ref(lp));
        let pg = d.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let sg = d.insert(pg, InstanceBuilder::new("ScreenGui").with_name("G"));
        let frame = d.insert(sg, InstanceBuilder::new("Frame").with_name("F"));
        let b = d.insert(frame, InstanceBuilder::new("TextButton").with_name("B").with_property("Modal", true));
        let mut layout = GuiLayoutMap::default();
        layout.insert(sg, gb([0.0, 0.0], [800.0, 600.0]));
        layout.insert(frame, gb([100.0, 100.0], [200.0, 200.0]));
        layout.insert(b, gb([120.0, 120.0], [50.0, 20.0]));
        let set = |d: &mut Document, r: Ref, k: &str, v: Variant| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(rbx_dom_weak::ustr(k), v);
        };
        assert!(modal_shown(&d, &layout), "a visible Modal button");
        set(&mut d, b, "Modal", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "Modal off");
        set(&mut d, b, "Modal", Variant::Bool(true));
        set(&mut d, frame, "Visible", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "an invisible ancestor");
        set(&mut d, frame, "Visible", Variant::Bool(true));
        set(&mut d, sg, "Enabled", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "a disabled ScreenGui");
        set(&mut d, sg, "Enabled", Variant::Bool(true));
        // Clipped away by a ClipsDescendants frame it lies outside of.
        layout.insert(b, gb([400.0, 120.0], [50.0, 20.0]));
        assert!(modal_shown(&d, &layout), "outside a frame that doesn't clip");
        set(&mut d, frame, "ClipsDescendants", Variant::Bool(true));
        assert!(!modal_shown(&d, &layout), "clipped by its frame");
        set(&mut d, frame, "ClipsDescendants", Variant::Bool(false));
        // Off the screen, or with no size.
        layout.insert(b, gb([900.0, 120.0], [50.0, 20.0]));
        assert!(!modal_shown(&d, &layout), "off screen");
        layout.insert(b, gb([120.0, 120.0], [0.0, 20.0]));
        assert!(!modal_shown(&d, &layout), "no width");
        // Not laid out: not drawn.
        layout.remove(&b);
        assert!(!modal_shown(&d, &layout), "not laid out");

        // CoreGui Modal button (e.g. SettingsHub's SettingsShield).
        let cg = d.find_child(root, "CoreGui").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui")));
        let csg = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("RobloxGui"));
        let cb = d.insert(csg, InstanceBuilder::new("TextButton").with_name("SettingsShield").with_property("Modal", true));
        layout.insert(csg, gb([0.0, 0.0], [800.0, 600.0]));
        layout.insert(cb, gb([0.0, 0.0], [800.0, 600.0]));
        assert!(modal_shown(&d, &layout), "CoreGui Modal button");
        assert!(
            modal_overrides_mouse_lock(&d, &layout, false),
            "a shown Modal button releases the mouse lock"
        );
        assert!(
            !modal_overrides_mouse_lock(&d, &layout, true),
            "holding the right mouse button keeps its lock priority"
        );
        set(&mut d, cb, "Visible", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "CoreGui Modal button hidden");
    }
}
