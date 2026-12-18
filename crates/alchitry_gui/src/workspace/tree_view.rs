use std::{collections::HashSet, f32::consts::FRAC_PI_2, rc::Rc, time::Duration};

use gpui_base::{Spring, motion::spring};
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, ContentMask, Context, Element, ElementId, FlexDirection,
    GlobalElementId, Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId,
    MouseButton, Overflow, ParentElement, Pixels, SharedString, StatefulInteractiveElement, Style,
    Styled, Window,
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        menu::{ContextMenuExt, PopupMenu},
    },
    div, point,
    prelude::FluentBuilder as _,
    px, radians, relative,
};

const TREE_ROW_GAP: f32 = 2.0;

pub(crate) struct ExpandShrink {
    id: ElementId,
    progress: f32,
    child: AnyElement,
}

#[derive(Clone, Copy, Default)]
struct ExpandShrinkState {
    height: Option<Pixels>,
}

impl ExpandShrink {
    fn new(id: impl Into<ElementId>, progress: f32, child: AnyElement) -> Self {
        Self {
            id: id.into(),
            progress: progress.clamp(0.0, 1.0),
            child,
        }
    }
}

impl Element for ExpandShrink {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout_id = self.child.request_layout(window, cx);
        let height = window.with_element_state(
            global_id.expect("ExpandShrink must have an id"),
            |state: Option<ExpandShrinkState>, _| {
                let state = state.unwrap_or_default();
                (state.height, state)
            },
        );
        let mut style = Style {
            flex_direction: FlexDirection::Column,
            overflow: point(Overflow::Hidden, Overflow::Hidden),
            ..Style::default()
        };
        style.min_size.height = px(0.0).into();
        style.size.width = relative(1.0).into();
        if self.progress < 1.0 {
            match height {
                None if self.progress > 0.0 => {}
                None => style.size.height = px(0.0).into(),
                Some(height) => style.size.height = (height * self.progress).into(),
            }
        }
        (
            window.request_layout(style, Some(child_layout_id), cx),
            child_layout_id,
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout_id: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let natural_bounds = window.layout_bounds(*child_layout_id);
        let natural_height = natural_bounds.size.height;
        let changed = window.with_element_state(
            global_id.expect("ExpandShrink must have an id"),
            |state: Option<ExpandShrinkState>, _| {
                let mut state = state.unwrap_or_default();
                let changed = state.height != Some(natural_height);
                state.height = Some(natural_height);
                (changed, state)
            },
        );
        if changed && self.progress > 0.0 && self.progress < 1.0 {
            window.request_animation_frame();
        }
        let offset_y = bounds.size.height - natural_height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.with_element_offset(point(px(0.0), offset_y), |window| {
                self.child.prepaint(window, cx);
            });
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.child.paint(window, cx);
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckState {
    Checked,
    Unchecked,
    Indeterminate,
}

#[derive(Default)]
pub(crate) struct TreeViewState {
    collapsed: HashSet<String>,
    default_collapsed_applied: HashSet<String>,
    checked_leaves: HashSet<String>,
}

impl TreeViewState {
    pub(crate) fn toggle(&mut self, key: impl Into<String>) {
        let key = key.into();
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
    }

    pub(crate) fn is_collapsed(&self, key: &str) -> bool {
        self.collapsed.contains(key)
    }

    #[allow(dead_code)]
    pub(crate) fn is_checked(&self, key: &str) -> bool {
        self.checked_leaves.contains(key)
    }

    pub(crate) fn checked_leaves(&self) -> impl Iterator<Item = &str> {
        self.checked_leaves.iter().map(String::as_str)
    }

    pub(crate) fn set_checked_leaf(&mut self, key: impl Into<String>, checked: bool) {
        let key = key.into();
        if checked {
            self.checked_leaves.insert(key);
        } else {
            self.checked_leaves.remove(&key);
        }
    }

    pub(crate) fn seed_collapsed(&mut self, keys: impl IntoIterator<Item = String>) {
        for key in keys {
            if self.default_collapsed_applied.insert(key.clone()) {
                self.collapsed.insert(key);
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn set_checked(&mut self, item: &TreeItem<impl Sized + 'static>, checked: bool) {
        let mut leaves = Vec::new();
        item.collect_leaf_keys(&mut leaves);
        for key in leaves {
            if checked {
                self.checked_leaves.insert(key);
            } else {
                self.checked_leaves.remove(&key);
            }
        }
    }

    pub(crate) fn check_state(&self, item: &TreeItem<impl Sized + 'static>) -> CheckState {
        let mut leaves = Vec::new();
        item.collect_leaf_keys(&mut leaves);
        let checked = leaves
            .iter()
            .filter(|key| self.checked_leaves.contains(*key))
            .count();
        if checked == 0 {
            CheckState::Unchecked
        } else if checked == leaves.len() {
            CheckState::Checked
        } else {
            CheckState::Indeterminate
        }
    }

    fn set_leaf_keys_checked(&mut self, keys: &[String], checked: bool) {
        for key in keys {
            if checked {
                self.checked_leaves.insert(key.clone());
            } else {
                self.checked_leaves.remove(key);
            }
        }
    }

    fn toggle_leaf_keys(&mut self, keys: &[String], locked: bool) -> Option<bool> {
        if locked {
            return None;
        }
        let checked = !matches!(self.check_state_for_keys(keys), CheckState::Checked);
        self.set_leaf_keys_checked(keys, checked);
        Some(checked)
    }
}

type RowClick<V> = Rc<dyn Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>)>;
type RowContextMenu = Rc<dyn Fn(PopupMenu) -> PopupMenu>;
type CheckChange<V> = Rc<dyn Fn(&mut V, &str, bool, &mut Context<V>)>;

pub(crate) struct TreeItem<V> {
    key: String,
    id: ElementId,
    label: SharedString,
    children: Option<Vec<TreeItem<V>>>,
    collapsed_icon: Option<IconName>,
    expanded_icon: Option<IconName>,
    leaf_icon: Option<IconName>,
    show_icon: bool,
    text_color: Option<Hsla>,
    selected: bool,
    checkbox: bool,
    check_locked: bool,
    emphasized: bool,
    bold: bool,
    large: bool,
    aria_label: Option<SharedString>,
    secondary_label: Option<SharedString>,
    secondary_color: Option<Hsla>,
    on_click: Option<RowClick<V>>,
    context_menu: Option<RowContextMenu>,
}

impl<V: 'static> TreeItem<V> {
    pub(crate) fn branch(
        key: impl Into<String>,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::new(key, id, label, Some(Vec::new()))
    }

    pub(crate) fn leaf(
        key: impl Into<String>,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::new(key, id, label, None)
    }

    fn new(
        key: impl Into<String>,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        children: Option<Vec<Self>>,
    ) -> Self {
        Self {
            key: key.into(),
            id: id.into(),
            label: label.into(),
            children,
            collapsed_icon: None,
            expanded_icon: None,
            leaf_icon: None,
            show_icon: true,
            text_color: None,
            selected: false,
            checkbox: false,
            check_locked: false,
            emphasized: false,
            bold: false,
            large: false,
            aria_label: None,
            secondary_label: None,
            secondary_color: None,
            on_click: None,
            context_menu: None,
        }
    }

    pub(crate) fn children(mut self, children: impl IntoIterator<Item = Self>) -> Self {
        self.children = Some(children.into_iter().collect());
        self
    }

    pub(crate) fn icon(mut self, icon: IconName) -> Self {
        self.leaf_icon = Some(icon.clone());
        self.collapsed_icon = Some(icon.clone());
        self.expanded_icon = Some(icon);
        self
    }

    pub(crate) fn icons(mut self, collapsed: IconName, expanded: IconName) -> Self {
        self.collapsed_icon = Some(collapsed);
        self.expanded_icon = Some(expanded);
        self
    }

    pub(crate) fn no_icon(mut self) -> Self {
        self.show_icon = false;
        self
    }

    pub(crate) fn bold(mut self, bold: bool) -> Self {
        self.bold = bold;
        self
    }

    pub(crate) fn text_color(mut self, color: Hsla) -> Self {
        self.text_color = Some(color);
        self
    }

    pub(crate) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub(crate) fn checkbox(mut self, checkbox: bool) -> Self {
        self.checkbox = checkbox;
        self
    }

    pub(crate) fn check_locked(mut self, locked: bool) -> Self {
        self.check_locked = locked;
        self
    }

    pub(crate) fn emphasized(mut self, emphasized: bool) -> Self {
        self.emphasized = emphasized;
        self
    }

    pub(crate) fn large(mut self, large: bool) -> Self {
        self.large = large;
        self
    }

    pub(crate) fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub(crate) fn secondary_label(mut self, label: impl Into<SharedString>, color: Hsla) -> Self {
        self.secondary_label = Some(label.into());
        self.secondary_color = Some(color);
        self
    }

    pub(crate) fn on_click(
        mut self,
        callback: impl Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(callback));
        self
    }

    pub(crate) fn context_menu(
        mut self,
        callback: impl Fn(PopupMenu) -> PopupMenu + 'static,
    ) -> Self {
        self.context_menu = Some(Rc::new(callback));
        self
    }

    fn collect_leaf_keys(&self, leaves: &mut Vec<String>) {
        match self.children.as_ref() {
            Some(children) if !children.is_empty() => {
                for child in children {
                    child.collect_leaf_keys(leaves);
                }
            }
            _ => leaves.push(self.key.clone()),
        }
    }
}

pub(crate) struct TreeView<V> {
    id: ElementId,
    items: Vec<TreeItem<V>>,
    state_mut: fn(&mut V) -> &mut TreeViewState,
    indent_step: f32,
    checkable: bool,
    on_check_change: Option<CheckChange<V>>,
}

impl<V: 'static> TreeView<V> {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        items: Vec<TreeItem<V>>,
        state_mut: fn(&mut V) -> &mut TreeViewState,
    ) -> Self {
        Self {
            id: id.into(),
            items,
            state_mut,
            indent_step: 14.0,
            checkable: false,
            on_check_change: None,
        }
    }

    pub(crate) fn indent_step(mut self, step: f32) -> Self {
        self.indent_step = step;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn checkable(mut self, checkable: bool) -> Self {
        self.checkable = checkable;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn on_check_change(
        mut self,
        callback: impl Fn(&mut V, &str, bool, &mut Context<V>) + 'static,
    ) -> Self {
        self.on_check_change = Some(Rc::new(callback));
        self
    }

    pub(crate) fn render(
        self,
        state: &TreeViewState,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> impl IntoElement {
        let mut tree = div()
            .id(self.id.clone())
            .flex()
            .flex_col()
            .gap(px(TREE_ROW_GAP));
        for item in &self.items {
            tree = tree.child(self.render_item(item, 0, state, window, cx));
        }
        tree
    }

    fn render_item(
        &self,
        item: &TreeItem<V>,
        depth: usize,
        state: &TreeViewState,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let has_children = item
            .children
            .as_ref()
            .is_some_and(|children| !children.is_empty());
        let collapsed = has_children && state.is_collapsed(&item.key);
        let expanded = has_children && !collapsed;
        let progress = if has_children {
            spring(
                (self.id.clone(), item.key.clone()),
                if expanded { 1.0 } else { 0.0 },
                Spring::new(Duration::from_millis(314)).with_damping(1.0),
                window,
                cx,
            )
        } else {
            0.0
        };
        let label_color = item.text_color.unwrap_or(cx.theme().foreground);
        let row_icon = if !item.show_icon {
            None
        } else if has_children {
            if collapsed {
                item.collapsed_icon.clone().or(Some(IconName::FolderClosed))
            } else {
                item.expanded_icon.clone().or(Some(IconName::FolderOpen))
            }
        } else {
            item.leaf_icon.clone().or(item.collapsed_icon.clone())
        };
        let key = item.key.clone();
        let on_click = item.on_click.clone();
        let state_mut = self.state_mut;
        let mut row = div()
            .id(item.id.clone())
            .flex()
            .items_center()
            .gap_1p5()
            .w_full()
            .pl(px(
                depth as f32 * self.indent_step + if has_children { 6. } else { 22. }
            ))
            .pr_2()
            .py_1()
            .rounded_sm()
            .when(item.selected, |this| {
                this.bg(cx.theme().selection.alpha(0.35))
            })
            .hover(|style| style.bg(cx.theme().muted.alpha(0.5)))
            .text_color(label_color)
            .when(item.large, |this| this.text_sm())
            .when(!item.large, |this| this.text_xs())
            .when(item.emphasized, |this| this.font_semibold())
            .when(item.bold, |this| this.font_bold())
            .when(has_children, |this| this.cursor_pointer());
        if has_children {
            row = row.child(
                Icon::new(IconName::ChevronRight)
                    .rotate(radians(progress * FRAC_PI_2))
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            );
        }
        if let Some(icon) = row_icon {
            row = row.child(Icon::new(icon).xsmall().text_color(label_color));
        }
        if self.checkable || (item.checkbox && !has_children) {
            let check_state = if item.check_locked {
                CheckState::Checked
            } else {
                state.check_state(item)
            };
            let check_icon = match check_state {
                CheckState::Checked => Some(IconName::Check),
                CheckState::Indeterminate => Some(IconName::Minus),
                CheckState::Unchecked => None,
            };
            let check_key = item.key.clone();
            let leaf_keys = {
                let mut leaves = Vec::new();
                item.collect_leaf_keys(&mut leaves);
                leaves
            };
            let check_callback = self.on_check_change.clone();
            let check_key_id = item.key.clone();
            let mut checkbox = div()
                .id((self.id.clone(), format!("tree-check-{check_key_id}")))
                .flex()
                .items_center()
                .justify_center()
                .size_3()
                .rounded_xs()
                .border_1()
                .border_color(cx.theme().muted_foreground)
                .when(check_state != CheckState::Unchecked, |this| {
                    this.bg(cx.theme().accent).border_color(cx.theme().accent)
                })
                .when(item.check_locked, |this| {
                    this.bg(cx.theme().muted_foreground)
                        .border_color(cx.theme().muted_foreground)
                })
                .when_some(check_icon, |this, icon| {
                    this.child(Icon::new(icon).xsmall().text_color(if item.check_locked {
                        cx.theme().background
                    } else {
                        cx.theme().foreground
                    }))
                })
                .when(item.check_locked, |this| this.opacity(0.7))
                .test_support();
            if !item.check_locked {
                checkbox = checkbox.on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    let Some(checked) = state_mut(view).toggle_leaf_keys(&leaf_keys, false) else {
                        return;
                    };
                    if let Some(callback) = &check_callback {
                        callback(view, &check_key, checked, cx);
                    }
                    cx.notify();
                }));
            }
            row = row.child(checkbox);
        }
        let has_secondary = item.secondary_label.is_some();
        let label_div = div().child(item.label.clone());
        row = row.child(if has_secondary {
            label_div.flex_none()
        } else {
            label_div.truncate()
        });
        if let (Some(label), Some(color)) = (&item.secondary_label, item.secondary_color) {
            row = row.child(
                div()
                    .flex_1()
                    .truncate()
                    .text_color(color)
                    .font_normal()
                    .child(label.clone()),
            );
        }
        if let Some(label) = &item.aria_label {
            row = row.aria_label(label.clone());
        }
        let mut row = row.test_support();
        if has_children || on_click.is_some() {
            row = row.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            row = row.on_click(cx.listener(move |view, event, window, cx| {
                cx.stop_propagation();
                if has_children && on_click.is_none() {
                    state_mut(view).toggle(key.clone());
                    cx.notify();
                }
                if let Some(callback) = &on_click {
                    callback(view, event, window, cx);
                }
            }));
        }
        let row = if let Some(context_menu) = item.context_menu.clone() {
            row.context_menu(move |menu, _, _| context_menu(menu))
                .into_any_element()
        } else {
            row.into_any_element()
        };

        let mut item_element = div().flex().flex_col().child(row);
        if has_children {
            let children = item.children.as_ref().unwrap();
            if expanded || progress > 0.0 {
                let mut child_content = div()
                    .id(format!("tree-content-{}", item.key))
                    .flex()
                    .flex_col()
                    .flex_none()
                    .pt(px(TREE_ROW_GAP))
                    .gap(px(TREE_ROW_GAP));
                for child in children {
                    child_content =
                        child_content.child(self.render_item(child, depth + 1, state, window, cx));
                }
                let reveal = ExpandShrink::new(
                    (self.id.clone(), format!("tree-reveal-{}", item.key)),
                    progress,
                    child_content.test_support().into_any_element(),
                );
                item_element = item_element.child(
                    div()
                        .id(format!("tree-reveal-{}", item.key))
                        .test_support()
                        .opacity(progress)
                        .child(reveal),
                );
            }
        }
        item_element.into_any_element()
    }
}

impl TreeViewState {
    fn check_state_for_keys(&self, keys: &[String]) -> CheckState {
        let checked = keys
            .iter()
            .filter(|key| self.checked_leaves.contains(*key))
            .count();
        if checked == 0 {
            CheckState::Unchecked
        } else if checked == keys.len() {
            CheckState::Checked
        } else {
            CheckState::Indeterminate
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(key: &str) -> TreeItem<()> {
        TreeItem::leaf(key.to_owned(), key.to_owned(), key.to_owned())
    }

    #[test]
    fn check_state_propagates_through_tree() {
        let branch =
            TreeItem::branch("branch", "branch", "Branch").children([leaf("one"), leaf("two")]);
        let mut state = TreeViewState::default();
        assert_eq!(state.check_state(&branch), CheckState::Unchecked);
        state.set_checked(&branch, true);
        assert_eq!(state.check_state(&branch), CheckState::Checked);
        state.set_checked(&leaf("one"), false);
        assert_eq!(state.check_state(&branch), CheckState::Indeterminate);
        state.set_checked(&branch, false);
        assert_eq!(state.check_state(&branch), CheckState::Unchecked);
    }

    #[test]
    fn locked_leaf_stays_checked_when_toggled() {
        let mut state = TreeViewState::default();
        state.set_checked_leaf("installed", true);

        assert_eq!(
            state.toggle_leaf_keys(&["installed".to_owned()], true),
            None
        );
        assert!(state.is_checked("installed"));
        assert_eq!(state.checked_leaves().collect::<Vec<_>>(), ["installed"]);
    }

    #[test]
    fn default_collapsed_keys_are_seeded_only_once() {
        let mut state = TreeViewState::default();
        state.seed_collapsed(["branch".to_owned()]);
        assert!(state.is_collapsed("branch"));
        state.toggle("branch");
        state.seed_collapsed(["branch".to_owned()]);
        assert!(!state.is_collapsed("branch"));
    }

    #[test]
    fn toggle_switches_between_collapsed_and_expanded() {
        let mut state = TreeViewState::default();
        assert!(!state.is_collapsed("branch"));
        state.toggle("branch");
        assert!(state.is_collapsed("branch"));
        state.toggle("branch");
        assert!(!state.is_collapsed("branch"));
    }
}
