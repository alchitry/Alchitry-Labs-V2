//! Reusable Compose-style `AnimatedVisibility` component for GPUI.
//!
//! Uses `gpui_base::motion::spring` keyed by `ElementId` so callers do not need
//! to manage animation state structs, and pairs it with [`ExpandShrink`] so
//! children slide smoothly along the horizontal or vertical axis and unmount
//! cleanly once collapsed.

use std::{ops::DerefMut, time::Duration};

use gpui_base::{Spring, motion::spring};
use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement, IntoElement, ParentElement, Styled, Window,
    base::TestSupportExt, div, prelude::FluentBuilder as _,
};

use super::expand_shrink::{ClipAlignment, ExpandShrink};

const SETTLED_HIDDEN_EPSILON: f32 = 0.001;
const DEFAULT_SPRING_DURATION: Duration = Duration::from_millis(280);

/// Layout expansion axis for [`VisibilityTransition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisibilityAxis {
    Vertical,
    Horizontal,
    None,
}

/// Configuration for [`animated_visibility`], modeled after Jetpack Compose's
/// `fadeIn`/`fadeOut` + `expandHorizontally`/`expandVertically` transitions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VisibilityTransition {
    pub(crate) axis: VisibilityAxis,
    pub(crate) align: ClipAlignment,
    pub(crate) fade: bool,
    pub(crate) spring: Spring,
}

#[allow(dead_code)]
impl VisibilityTransition {
    /// Slides vertically (height `0 <-> natural_height`) with an opacity fade.
    pub(crate) fn expand_vertically() -> Self {
        Self {
            axis: VisibilityAxis::Vertical,
            align: ClipAlignment::End,
            fade: true,
            spring: Spring::new(DEFAULT_SPRING_DURATION).with_damping(1.0),
        }
    }

    /// Slides horizontally (width `0 <-> natural_width`) with an opacity fade.
    pub(crate) fn expand_horizontally() -> Self {
        Self {
            axis: VisibilityAxis::Horizontal,
            align: ClipAlignment::End,
            fade: true,
            spring: Spring::new(DEFAULT_SPRING_DURATION).with_damping(1.0),
        }
    }

    /// Fades opacity without changing layout dimensions.
    pub(crate) fn fade_only() -> Self {
        Self {
            axis: VisibilityAxis::None,
            align: ClipAlignment::Start,
            fade: true,
            spring: Spring::new(Duration::from_millis(220)).with_damping(1.0),
        }
    }

    pub(crate) fn with_fade(mut self, fade: bool) -> Self {
        self.fade = fade;
        self
    }

    pub(crate) fn with_align(mut self, align: ClipAlignment) -> Self {
        self.align = align;
        self
    }

    pub(crate) fn with_spring(mut self, spring: Spring) -> Self {
        self.spring = spring;
        self
    }
}

/// Conditionally mounts and animates `build_child` in and out when `visible`
/// changes, similar to Compose's `AnimatedVisibility`.
///
/// - Returns `None` once `!visible` and the exit spring has settled, so hidden
///   content is unmounted and takes zero layout space.
/// - Keeps content mounted while entering or exiting and smoothly drives size
///   and opacity from the spring progress.
/// - Place spacing (e.g. `pl_3()` / `pt_2()`) *inside* `build_child` rather
///   than using a parent flex `gap` around optional items so spacing collapses
///   to zero without snapping on unmount.
pub(crate) fn animated_visibility<C, E>(
    id: impl Into<ElementId>,
    visible: bool,
    transition: VisibilityTransition,
    window: &mut Window,
    cx: &mut C,
    build_child: impl FnOnce(&mut Window, &mut C) -> E,
) -> Option<AnyElement>
where
    C: DerefMut<Target = App>,
    E: IntoElement,
{
    let id: ElementId = id.into();
    let progress = spring(
        (id.clone(), "spring"),
        if visible { 1.0_f32 } else { 0.0_f32 },
        transition.spring,
        window,
        &mut **cx,
    )
    .clamp(0.0, 1.0);

    if !visible && progress <= SETTLED_HIDDEN_EPSILON {
        return None;
    }

    let child = build_child(window, cx).into_any_element();
    let body: AnyElement = match transition.axis {
        VisibilityAxis::Vertical => {
            // `flex_none` prevents Taffy from shrinking the child's intrinsic
            // height while the reveal container is smaller than natural height.
            let inner = div().flex_none().w_full().child(child).into_any_element();
            ExpandShrink::vertical((id.clone(), "clip"), progress, transition.align, inner)
                .into_any_element()
        }
        VisibilityAxis::Horizontal => {
            // `flex_none` prevents Taffy from compressing inputs/controls while
            // the horizontal slide container animates between 0px and natural width.
            let inner = div().flex_none().child(child).into_any_element();
            ExpandShrink::horizontal((id.clone(), "clip"), progress, transition.align, inner)
                .into_any_element()
        }
        VisibilityAxis::None => child,
    };

    Some(
        div()
            .id(id)
            .test_support()
            .flex_none()
            .when(transition.axis == VisibilityAxis::Vertical, |this| {
                this.w_full()
            })
            .when(transition.fade, |this| this.opacity(progress))
            .child(body)
            .into_any_element(),
    )
}
