//! Dropdown menu helper wrapping `gpui_kit`'s [`Popover`] and [`PopupMenu`]
//! with Alchitry Labs' theme-aware [`popup_shadow`].

use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, App, Bounds, Context, DismissEvent, Element, ElementId, Entity,
    FocusHandle, Focusable, GlobalElementId, InspectorElementId, InteractiveElement, IntoElement,
    LayoutId, Pixels, RenderOnce, SharedString, Styled, Window,
    component::{ActiveTheme, Selectable, button::Button, menu::PopupMenu, popover::Popover},
};

use super::buttons::{LabsButton, popup_shadow};

type MenuBuilder = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Extension trait for attaching a [`PopupMenu`] dropdown with Alchitry Labs'
/// theme-aware [`popup_shadow`] to interactive trigger elements (such as
/// [`Button`]).
pub(crate) trait LabsDropdownMenu:
    Styled + Selectable + InteractiveElement + IntoElement + 'static
{
    /// Attach a dropdown menu anchored to [`Anchor::TopLeft`].
    fn dropdown_menu(
        self,
        f: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> LabsDropdownMenuPopover<Self> {
        self.dropdown_menu_with_anchor(Anchor::TopLeft, f)
    }

    /// Attach a dropdown menu anchored to the given corner.
    fn dropdown_menu_with_anchor(
        mut self,
        anchor: impl Into<Anchor>,
        f: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> LabsDropdownMenuPopover<Self> {
        let id = self.interactivity().element_id.clone();
        LabsDropdownMenuPopover::new(id.unwrap_or(0.into()), anchor, self, f)
    }
}

impl LabsDropdownMenu for Button {}
impl LabsDropdownMenu for LabsButton {}

/// Popover-backed dropdown menu carrying Alchitry Labs' [`popup_shadow`].
#[derive(IntoElement)]
pub(crate) struct LabsDropdownMenuPopover<T: Selectable + IntoElement + 'static> {
    id: ElementId,
    anchor: Anchor,
    trigger: T,
    builder: MenuBuilder,
}

impl<T> LabsDropdownMenuPopover<T>
where
    T: Selectable + IntoElement + 'static,
{
    fn new(
        id: ElementId,
        anchor: impl Into<Anchor>,
        trigger: T,
        builder: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        Self {
            id: SharedString::from(format!("dropdown-menu:{id:?}")).into(),
            anchor: anchor.into(),
            trigger,
            builder: Rc::new(builder),
        }
    }
}

#[derive(Default)]
struct DropdownMenuState {
    menu: Option<Entity<PopupMenu>>,
}

impl<T> RenderOnce for LabsDropdownMenuPopover<T>
where
    T: Selectable + IntoElement + 'static,
{
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        TriggerFocus::new(self.id.clone(), move |trigger_focus, window, cx| {
            self.render_popover(trigger_focus, window, cx)
                .into_any_element()
        })
    }
}

impl<T> LabsDropdownMenuPopover<T>
where
    T: Selectable + IntoElement + 'static,
{
    fn render_popover(
        self,
        trigger_focus: FocusHandle,
        window: &mut Window,
        cx: &mut App,
    ) -> Popover {
        let builder = self.builder.clone();
        let menu_state =
            window.use_keyed_state(self.id.clone(), cx, |_, _| DropdownMenuState::default());
        let menu_state_for_close = menu_state.downgrade();
        let theme = cx.theme();
        let radius = theme.radius;
        let is_dark = theme.is_dark();

        // `PopupMenu` always renders its own `.popover_style(cx)` (1px translucent
        // ring + subtle 0.1-alpha shadow) and cannot be styled directly. Wrapping it
        // in an unpadded `Popover` carrying `popup_shadow` paints our deeper,
        // theme-aware drop shadow behind the opaque menu while preserving its
        // hairline ring.
        Popover::new(SharedString::from(format!("popover:{}", self.id)))
            .appearance(false)
            .overlay_closable(false)
            .rounded(radius)
            .shadow(popup_shadow(is_dark))
            .trigger(self.trigger)
            .anchor(self.anchor)
            .on_open_change(move |open, _window, cx| {
                if !*open {
                    let _ = menu_state_for_close.update(cx, |state, _| {
                        state.menu = None;
                    });
                }
            })
            .content(move |_, window, cx| {
                match menu_state.read(cx).menu.clone() {
                    Some(menu) => menu,
                    None => {
                        let builder = builder.clone();
                        let trigger_focus_for_menu = trigger_focus.clone();
                        // Use `trigger_focus` (mounted on the trigger's dispatch node
                        // in the previous frame) rather than `window.focused(cx)`,
                        // which `PopoverState` has already moved to the popover's
                        // own handle before `.content(...)` runs.
                        let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
                            builder(menu.action_context(trigger_focus_for_menu), window, cx)
                        });
                        menu_state.update(cx, |state, _| {
                            state.menu = Some(menu.clone());
                        });
                        menu.focus_handle(cx).focus(window, cx);

                        // Hold weak handles to avoid a reference cycle between
                        // `menu_state`, `menu`, and this subscription.
                        let popover_state = cx.entity().downgrade();
                        let trigger_focus_for_dismiss = trigger_focus.clone();
                        window
                            .subscribe(&menu, cx, {
                                let menu_state = menu_state.downgrade();
                                move |menu, _: &DismissEvent, window, cx| {
                                    // `PopupMenu::dismiss` runs before this subscriber and
                                    // focuses `action_context` (`trigger_focus`). If focus
                                    // has not been moved elsewhere by a menu item handler,
                                    // hand focus back inside the popover so
                                    // `PopoverState::dismiss` sees `contains_focused == true`
                                    // and restores the user's original pre-open focus (or
                                    // blurs cleanly when nothing was focused).
                                    if window.focused(cx).as_ref()
                                        == Some(&trigger_focus_for_dismiss)
                                    {
                                        menu.focus_handle(cx).focus(window, cx);
                                    }
                                    if let Some(popover_state) = popover_state.upgrade() {
                                        popover_state.update(cx, |state, cx| {
                                            state.dismiss(window, cx);
                                        });
                                    }
                                    let _ = menu_state.update(cx, |state, _| {
                                        state.menu = None;
                                    });
                                }
                            })
                            .detach();

                        menu
                    }
                }
            })
    }
}

type TriggerFocusBuild = Box<dyn FnOnce(FocusHandle, &mut Window, &mut App) -> AnyElement>;

/// Registers an unfocused [`FocusHandle`] on the trigger's dispatch node so
/// action shortcut hints and action dispatch resolve against the trigger's
/// ancestor key contexts on the first frame the menu opens.
struct TriggerFocus {
    id: ElementId,
    build: Option<TriggerFocusBuild>,
}

#[derive(Default)]
struct TriggerFocusState {
    focus_handle: Option<FocusHandle>,
}

struct TriggerFocusFrame {
    focus_handle: FocusHandle,
    child: AnyElement,
}

impl TriggerFocus {
    fn new(
        id: ElementId,
        build: impl FnOnce(FocusHandle, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id,
            build: Some(Box::new(build)),
        }
    }
}

impl Element for TriggerFocus {
    type RequestLayoutState = TriggerFocusFrame;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let focus_handle =
            window.with_optional_element_state::<TriggerFocusState, _>(id, |state, _| {
                let mut state = state.flatten().unwrap_or_default();
                let focus_handle = state
                    .focus_handle
                    .get_or_insert_with(|| cx.focus_handle())
                    .clone();
                (focus_handle, Some(state))
            });
        let build = self.build.take().expect("TriggerFocus is laid out once");
        let mut child = build(focus_handle.clone(), window, cx);
        let layout_id = child.request_layout(window, cx);

        (
            layout_id,
            TriggerFocusFrame {
                focus_handle,
                child,
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        frame: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_focus_handle(&frame.focus_handle, cx);
        frame.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        frame: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        frame.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use gpui_kit::{
        AppContext, KeyBinding, MouseButton, ParentElement as _, Render, TestAppContext,
        WeakEntity, actions,
        base::Root,
        component::menu::PopupMenuItem,
        div, point, px,
        test::{TestQueryExt, TestWindowExt},
    };

    use super::*;

    actions!(labs_dropdown_menu_test, [TestCopyAction]);

    const TEST_CONTEXT: &str = "LabsDropdownMenuTestContext";

    struct ShortcutHintRoot {
        frames: Rc<Cell<usize>>,
        dispatched: Rc<RefCell<usize>>,
        prior_focus: FocusHandle,
        captured_menu: Rc<RefCell<Option<WeakEntity<PopupMenu>>>>,
    }

    impl Render for ShortcutHintRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.frames.set(self.frames.get() + 1);
            let dispatched = self.dispatched.clone();
            let captured = self.captured_menu.clone();
            div()
                .size_full()
                .key_context(TEST_CONTEXT)
                .on_action(move |_: &TestCopyAction, _, _| {
                    *dispatched.borrow_mut() += 1;
                })
                .child(
                    div()
                        .id("prior-focus-target")
                        .track_focus(&self.prior_focus)
                        .w(px(40.))
                        .h(px(20.)),
                )
                .child(
                    Button::new("labs-dropdown-trigger")
                        .label("Menu")
                        .w(px(100.))
                        .h(px(30.))
                        .dropdown_menu(move |menu, _, cx| {
                            *captured.borrow_mut() = Some(cx.entity().downgrade());
                            menu.menu("Copy Item", Box::new(TestCopyAction))
                                .item(PopupMenuItem::new("Plain Item"))
                        }),
                )
        }
    }

    #[gpui_kit::test]
    fn dropdown_resolves_first_frame_shortcut_hints_and_dispatches_actions(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.bind_keys([KeyBinding::new(
                "ctrl-shift-y",
                TestCopyAction,
                Some(TEST_CONTEXT),
            )]);
        });

        let frames = Rc::new(Cell::new(0usize));
        let dispatched = Rc::new(RefCell::new(0usize));
        let captured = Rc::new(RefCell::new(None));
        let (_, vcx) = cx.add_window_view({
            let frames = frames.clone();
            let dispatched = dispatched.clone();
            let captured = captured.clone();
            move |window, cx| {
                let root_view = cx.new(|cx| ShortcutHintRoot {
                    frames,
                    dispatched,
                    prior_focus: cx.focus_handle(),
                    captured_menu: captured,
                });
                Root::new(root_view, window, cx)
            }
        });

        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.focused(cx).is_none());
        });
        let trigger_center =
            vcx.update(|window, _| window.find("labs-dropdown-trigger").bounds().center());
        let frames_before_open = frames.get();

        // Single mouse down opens the dropdown on the very next frame; shortcut
        // hints must resolve on that first open frame.
        vcx.simulate_mouse_down(trigger_center, MouseButton::Left, Default::default());
        assert_eq!(
            frames.get(),
            frames_before_open + 1,
            "clicking the trigger must paint the open menu in a single frame"
        );
        assert!(
            vcx.debug_bounds("kbd:ctrl-shift-y").is_some(),
            "context-scoped shortcut hint must paint on the first frame the dropdown opens"
        );

        vcx.update(|window, cx| {
            let menu = captured
                .borrow()
                .as_ref()
                .and_then(|weak| weak.upgrade())
                .expect("menu should be alive while open");
            assert!(
                menu.read(cx).focus_handle(cx).is_focused(window),
                "opening dropdown should focus the PopupMenu"
            );

            let item = window.find_by_label("Copy Item");
            window.click(item.path().last().unwrap().clone(), cx);
            window.render_frame(cx);
        });

        assert_eq!(*dispatched.borrow(), 1);
    }

    #[gpui_kit::test]
    fn dropdown_restores_prior_focus_and_avoids_dangling_focus_on_dismiss(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.bind_keys([KeyBinding::new(
                "ctrl-shift-y",
                TestCopyAction,
                Some(TEST_CONTEXT),
            )]);
        });

        let dispatched = Rc::new(RefCell::new(0usize));
        let captured = Rc::new(RefCell::new(None));
        let prior_focus_slot: Rc<RefCell<Option<FocusHandle>>> = Rc::new(RefCell::new(None));
        let (_, vcx) = cx.add_window_view({
            let dispatched = dispatched.clone();
            let captured = captured.clone();
            let prior_focus_slot = prior_focus_slot.clone();
            move |window, cx| {
                let root_view = cx.new(|cx| {
                    let prior_focus = cx.focus_handle();
                    *prior_focus_slot.borrow_mut() = Some(prior_focus.clone());
                    ShortcutHintRoot {
                        frames: Rc::new(Cell::new(0)),
                        dispatched,
                        prior_focus,
                        captured_menu: captured,
                    }
                });
                Root::new(root_view, window, cx)
            }
        });

        let prior_focus = prior_focus_slot.borrow().clone().unwrap();

        // Case 1: With prior focus set, Escape dismisses the menu and restores prior focus.
        let trigger_center = vcx.update(|window, cx| {
            window.render_frame(cx);
            prior_focus.focus(window, cx);
            window.render_frame(cx);
            assert!(prior_focus.is_focused(window));
            window.find("labs-dropdown-trigger").bounds().center()
        });
        vcx.simulate_mouse_down(trigger_center, MouseButton::Left, Default::default());
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_some());
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_none());
            assert!(
                prior_focus.is_focused(window),
                "prior focus should be restored when dropdown is dismissed"
            );
        });

        // Case 2: With no prior focus, dismissing blurs cleanly back to `None`
        // rather than leaving focus dangling on an unmounted popover handle.
        vcx.update(|window, cx| {
            window.blur(cx);
            window.render_frame(cx);
            assert!(window.focused(cx).is_none());
        });
        vcx.simulate_mouse_down(trigger_center, MouseButton::Left, Default::default());
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_some());
        });

        // Click outside the menu to dismiss.
        vcx.simulate_mouse_down(
            point(px(300.), px(300.)),
            MouseButton::Left,
            Default::default(),
        );
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_none());
            assert!(
                window.focused(cx).is_none(),
                "dismissing a dropdown opened with no prior focus should blur cleanly to None"
            );
        });
    }

    #[gpui_kit::test]
    fn dropdown_releases_popup_menu_when_window_closes_while_open(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });

        let captured = Rc::new(RefCell::new(None));
        {
            let (_, vcx) = cx.add_window_view({
                let captured = captured.clone();
                move |window, cx| {
                    let root_view = cx.new(|cx| ShortcutHintRoot {
                        frames: Rc::new(Cell::new(0)),
                        dispatched: Rc::new(RefCell::new(0)),
                        prior_focus: cx.focus_handle(),
                        captured_menu: captured,
                    });
                    Root::new(root_view, window, cx)
                }
            });

            let trigger_center = vcx.update(|window, cx| {
                window.render_frame(cx);
                window.find("labs-dropdown-trigger").bounds().center()
            });
            vcx.simulate_mouse_down(trigger_center, MouseButton::Left, Default::default());
            vcx.run_until_parked();
            assert!(
                captured
                    .borrow()
                    .as_ref()
                    .and_then(|weak| weak.upgrade())
                    .is_some(),
                "PopupMenu should be alive while open"
            );

            // Close the window without dismissing the menu.
            vcx.update(|window, _| window.remove_window());
            vcx.run_until_parked();
        }

        assert!(
            captured
                .borrow()
                .as_ref()
                .and_then(|weak| weak.upgrade())
                .is_none(),
            "PopupMenu must be released without leaking when the window closes while open"
        );
        cx.update(|cx| {
            assert!(
                !gpui_base::GlobalState::is_in_deferred_context(cx),
                "the popover's deferred registration must be released with the window"
            );
        });
    }
}
