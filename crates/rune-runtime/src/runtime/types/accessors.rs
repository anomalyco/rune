//! Access to packed node state, cold metadata, and the placeholder used during commit reuse.

use super::{Anim, Elision, InputSpec, Node, NodeCold, NodeColdSlot, NodeFlags, NodeGeomFlags, NodeId, NodeKey, NodeLayoutFlags, NodePath, NodeTables, ParentIdx, RowLayout, Visual};

impl Node {
    #[inline]
    #[doc(hidden)] pub fn cold_mut(&mut self) -> &mut NodeCold {
        &mut self.cold
    }

    /// Relocated inline portal metadata when this node is an [`El::portal`](crate::El::portal) root.
    #[inline]
    #[doc(hidden)] pub fn portal_meta(&self) -> Option<&crate::el::PortalMeta> {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.portal.as_deref()).and_then(|p| p.meta.as_ref())
    }

    /// Full logical owner path when this node is a relocated [`El::portal`](crate::El::portal) root.
    #[inline]
    #[doc(hidden)] pub fn portal_owner_path(&self) -> Option<&str> {
        self.portal_meta().map(|m| m.owner_path.as_ref())
    }

    /// Whether one or more [`El::portal`](crate::El::portal) attachments were authored on this node.
    #[inline]
    #[doc(hidden)] pub fn owns_portal(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.portal.as_deref()).is_some_and(|p| p.owns_portal)
    }

    /// Whether a platform behind-window system material (`El::system_material`) is set.
    #[inline]
    #[doc(hidden)] pub fn has_material(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.material.is_some())
    }

    /// Whether this node participates in portal ownership, target hosting, or relocated root state.
    #[inline]
    #[doc(hidden)] pub fn has_portal_state(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.portal.as_deref()).is_some_and(|p| {
            p.owns_portal || p.overlay_target.is_some() || p.meta.is_some()
        })
    }

    /// Whether this node is a relocated portal root with visible surface paint or interactive hit
    /// semantics (transparent full-window layout wrappers return `false` so they do not steal wheel
    /// scrolling or swallow modal outside-click dismissal).
    #[inline]
    #[doc(hidden)] pub fn is_portal_surface(&self) -> bool {
        self.portal_meta().is_some()
            && !self.above.as_ref().is_some_and(|a| a.backdrop)
            && (self.vis_flags.hit()
                || self.vis.fill.a > 0.0
                || self.vis.border_width() > 0.0
                || self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.material.is_some())
                || self.vis.cold.get().is_some_and(|v| {
                    v.gradient.is_some()
                        || v.radial.is_some()
                        || v.pixels.is_some()
                        || v.has_surface()
                        || v.shape.is_some()
                        || v.shape_builder.is_some()
                })
                || self.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                || self.focus.get().is_some_and(|f| f.enabled))
    }

    /// Whether a live `Rect` binding (`El::live_rect`) owns this node's scene frame.
    #[inline]
    #[doc(hidden)] pub fn has_live_rect(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.live.iter().any(|b| b.property == crate::live::Property::Rect))
    }

    #[inline]
    #[doc(hidden)] pub fn clear_run_layout(&mut self) {
        if self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.run_layout.is_some()) {
            self.cold_mut().rare_mut().run_layout = None;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_tabular_layout(&mut self) {
        if self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.tabular_layout.is_some()) {
            self.cold_mut().rare_mut().tabular_layout = None;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_elided(&mut self, elided: Option<Elision>) {
        if elided.is_some() || self.cold.get().is_some_and(|c| c.elided.is_some()) {
            self.cold_mut().elided = elided;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn input_mut(&mut self) -> Option<&mut InputSpec> {
        if self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()) {
            self.cold_mut().rare_mut().input.as_deref_mut()
        } else {
            None
        }
    }

    #[inline(always)] #[doc(hidden)] pub const fn in_row(&self) -> RowLayout { self.flags.in_row() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)] #[doc(hidden)] pub fn set_in_row(&mut self, row: RowLayout) { self.flags.set_in_row(row); }
    #[inline(always)] #[doc(hidden)] pub const fn width_leads(&self) -> bool { self.flags.has(NodeFlags::WIDTH_LEADS) }
    #[inline(always)] #[doc(hidden)] pub const fn instant_changes(&self) -> bool { self.flags.has(NodeFlags::INSTANT_CHANGES) }
    #[inline(always)] #[doc(hidden)] pub const fn animated_changes(&self) -> bool { self.flags.has(NodeFlags::ANIMATED_CHANGES) }
    #[inline(always)] #[doc(hidden)] pub const fn instant_entrances(&self) -> bool { self.flags.has(NodeFlags::INSTANT_ENTRANCES) }
    #[inline(always)] #[doc(hidden)] pub const fn streaming(&self) -> bool { self.flags.has(NodeFlags::STREAMING) }
    #[inline(always)] #[doc(hidden)] pub const fn whole(&self) -> bool { self.flags.has(NodeFlags::WHOLE) }
    #[inline(always)] #[doc(hidden)] pub const fn directed(&self) -> bool { self.flags.has(NodeFlags::DIRECTED) }
    #[inline(always)] #[doc(hidden)] pub const fn pin(&self) -> crate::el::Pin { self.flags.pin() }
    #[inline(always)] #[doc(hidden)] pub const fn scale_track(&self) -> bool { self.flags.has(NodeFlags::SCALE_TRACK) }
    #[inline(always)] #[doc(hidden)] pub fn set_scale_track(&mut self, on: bool) { self.flags.set(NodeFlags::SCALE_TRACK, on); }
    #[inline(always)] #[doc(hidden)] pub const fn group_fade(&self) -> bool { self.flags.has(NodeFlags::GROUP_FADE) }
    #[inline(always)] #[doc(hidden)] pub fn set_group_fade(&mut self, on: bool) { self.flags.set(NodeFlags::GROUP_FADE, on); }
    #[inline(always)] #[doc(hidden)] pub const fn virtual_mount(&self) -> bool { self.flags.has(NodeFlags::VIRTUAL_MOUNT) }
    #[inline(always)] #[doc(hidden)] pub fn set_virtual_mount(&mut self, on: bool) { self.flags.set(NodeFlags::VIRTUAL_MOUNT, on); }
    #[inline(always)] #[doc(hidden)] pub const fn virtual_list(&self) -> bool { self.flags.has(NodeFlags::VIRTUAL_LIST) }
    #[inline(always)] #[doc(hidden)] pub const fn virtual_items(&self) -> bool { self.flags.has(NodeFlags::VIRTUAL_ITEMS) }
    #[inline(always)] #[doc(hidden)] pub const fn selection_group(&self) -> bool { self.flags.has(NodeFlags::SELECTION_GROUP) }
    #[inline(always)] #[doc(hidden)] pub fn window_drag(&self) -> crate::el::WindowDrag { self.cold.window_drag }
    #[inline(always)] #[doc(hidden)] pub fn modal_exempt(&self) -> bool { self.cold.modal_exempt }
    #[inline(always)] #[doc(hidden)] pub fn is_contents(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.contents)
    }
    /// Whether this node currently acts as a CSS `display: contents` wrapper (has a parent box to
    /// promote children into, is not an anchored overlay, and is not inside a hidden subtree).
    #[inline(always)] #[doc(hidden)] pub fn is_contents_active(&self) -> bool {
        !self.hidden()
            && self.parent().is_some()
            && self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.contents && r.above.is_none())
    }
    #[inline(always)] #[doc(hidden)] pub const fn ime_cursor(&self) -> bool { self.flags.has(NodeFlags::IME_CURSOR) }
    #[inline(always)] #[doc(hidden)] pub const fn ime_option_as_alt(&self) -> crate::OptionAsAlt { self.flags.ime_option_as_alt() }
    #[inline(always)] #[doc(hidden)] pub fn ime_purpose(&self) -> crate::ImePurpose { self.cold.ime_purpose }
    #[inline(always)] #[doc(hidden)] pub fn private_input(&self) -> bool { self.cold.private_input }
    #[inline] #[doc(hidden)] pub fn large_content(&self) -> Option<&crate::el::LargeContentSpec> {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.large_content.as_deref())
    }
    #[inline(always)] #[doc(hidden)] pub const fn hidden(&self) -> bool { self.flags.has(NodeFlags::HIDDEN) }
    #[inline(always)] #[doc(hidden)] pub const fn inert(&self) -> bool { self.flags.has(NodeFlags::INERT) }
    #[inline(always)] #[doc(hidden)] pub fn set_inert(&mut self, on: bool) { self.flags.set(NodeFlags::INERT, on); }
    #[inline(always)] #[doc(hidden)] pub const fn selection_off(&self) -> bool { self.flags.has(NodeFlags::SELECTION_OFF) }
    #[inline(always)] #[doc(hidden)] pub fn set_selection_off(&mut self, on: bool) { self.flags.set(NodeFlags::SELECTION_OFF, on); }
    #[inline(always)] #[doc(hidden)] pub const fn flow(&self) -> crate::el::Flow { self.flags.flow() }
    #[inline(always)] #[doc(hidden)] pub const fn in_whole_rows(&self) -> bool { self.flags.has(NodeFlags::IN_WHOLE_ROWS) }
    #[inline(always)] #[doc(hidden)] pub const fn in_flow(&self) -> bool { self.flags.has(NodeFlags::IN_FLOW) }
    #[inline(always)] #[doc(hidden)] pub const fn is_implicit_static(&self) -> bool { self.flags.has(NodeFlags::IMPLICIT_STATIC) }
    #[inline(always)] #[doc(hidden)] pub const fn has_table_overflow(&self) -> bool {
        self.motion_idx == NodeTables::OVERFLOW
            || self.hover_within_idx == NodeTables::OVERFLOW
            || self.lang_idx == NodeTables::OVERFLOW
    }
    #[inline] #[doc(hidden)] pub fn same_motion(&self, other: &Self) -> bool {
        if self.motion_idx != other.motion_idx {
            return false;
        }
        if self.motion_idx == NodeTables::OVERFLOW {
            let a = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.motion_overflow);
            let b = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.motion_overflow);
            a == b
        } else {
            true
        }
    }
    #[inline] #[doc(hidden)] pub fn same_hover_within(&self, other: &Self) -> bool {
        if self.hover_within_idx != other.hover_within_idx {
            return false;
        }
        if self.hover_within_idx == NodeTables::OVERFLOW {
            let a = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.hover_within_overflow.as_deref());
            let b = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.hover_within_overflow.as_deref());
            a == b
        } else {
            true
        }
    }
    #[inline] #[doc(hidden)] pub fn same_lang(&self, other: &Self) -> bool {
        if self.lang_idx != other.lang_idx {
            return false;
        }
        if self.lang_idx == NodeTables::OVERFLOW {
            let a = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.lang_overflow);
            let b = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.lang_overflow);
            a == b
        } else {
            true
        }
    }
    #[inline] #[doc(hidden)] pub fn font_synthesis(&self) -> crate::text::FontSynthesis {
        self.cold.get().and_then(|c| c.rare.get()).map_or(crate::text::FontSynthesis::ALL, |r| r.font_synthesis)
    }
    #[inline] #[doc(hidden)] pub fn calibrate_baseline(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.calibrate_baseline)
    }
    #[inline(always)] #[doc(hidden)] pub const fn collapsing(&self) -> bool { self.flags.has(NodeFlags::COLLAPSING) }
    /// Effective rectangular clip axes for children (`None` when neither clipped nor scrollable).
    /// Scroll viewports always clip both axes to their viewport rect.
    #[inline(always)]
    #[doc(hidden)] pub fn clip_axes(&self) -> Option<crate::el::ClipAxes> {
        if self.scroll.is_some() {
            Some(crate::el::ClipAxes::Both)
        } else if self.vis.clip.is_some() {
            Some(self.vis.clip_axes)
        } else {
            None
        }
    }
    /// Axes intersected into the child clip rect inside paint walks (a collapsing node clips both
    /// axes even when its resting clip is single-axis).
    #[inline(always)]
    #[doc(hidden)] pub fn child_clip_axes(&self) -> crate::el::ClipAxes {
        if self.collapsing() || self.scroll.is_some() {
            crate::el::ClipAxes::Both
        } else {
            self.vis.clip_axes
        }
    }
    #[inline(always)]
    #[doc(hidden)] pub fn clips_both_axes(&self) -> bool {
        self.clip_axes() == Some(crate::el::ClipAxes::Both)
    }
    #[inline(always)]
    #[doc(hidden)] pub fn clips_y(&self) -> bool {
        self.clip_axes().is_some_and(crate::el::ClipAxes::y)
    }
    #[inline(always)] #[doc(hidden)] pub fn set_collapsing(&mut self, on: bool) { self.flags.set(NodeFlags::COLLAPSING, on); }
    #[inline(always)] #[doc(hidden)] pub const fn rebuilt(&self) -> bool { self.flags.has(NodeFlags::REBUILT) }
    #[inline(always)] #[doc(hidden)] pub const fn repainted(&self) -> bool { self.flags.has(NodeFlags::REPAINTED) }
    #[inline(always)] #[doc(hidden)] pub fn clear_repainted(&mut self) { self.flags.set(NodeFlags::REPAINTED, false); }
    #[inline(always)] #[doc(hidden)] pub fn clear_commit_marks(&mut self) { self.flags.clear_commit_marks(); }
    #[inline(always)] #[doc(hidden)] pub const fn freeze_while_selected(&self) -> bool { self.flags.has(NodeFlags::FREEZE_WHILE_SELECTED) }
    #[inline(always)] #[doc(hidden)] pub const fn in_secure(&self) -> bool { self.flags.has(NodeFlags::IN_SECURE) }
    #[inline(always)] #[doc(hidden)] pub const fn deferred_offscreen(&self) -> bool { self.flags.has(NodeFlags::DEFERRED_OFFSCREEN) }
    #[inline(always)] #[doc(hidden)] pub fn set_deferred_offscreen(&mut self, on: bool) {
        self.flags.set(NodeFlags::DEFERRED_OFFSCREEN, on);
        if on { self.layout_flags.set_layout_released(false); }
    }
    #[inline(always)] #[doc(hidden)] pub const fn layout_released(&self) -> bool { self.layout_flags.layout_released() }
    #[inline(always)] #[doc(hidden)] pub fn set_layout_released(&mut self, on: bool) { self.layout_flags.set_layout_released(on); }

    /// Whether this node is exempt from system Smart Invert ([`Cx::invert_colors`](crate::Cx::invert_colors)):
    /// an explicit [`El::ignores_invert_colors`](crate::El::ignores_invert_colors) wins, else
    /// `true` for untinted raster images, video/native surfaces, and hosted native views.
    #[inline]
    #[doc(hidden)] pub fn ignores_invert_colors(&self) -> bool {
        if let Some(explicit) = self.vis.cold.get().and_then(|c| c.ignores_invert_colors) {
            return explicit;
        }
        self.native_view.is_some()
            || self.vis.cold.get().is_some_and(|c| {
                (c.pixels.is_some() && c.pixels_tint.is_none()) || c.has_surface()
            })
    }

    /// Zero-allocation placeholder stored in dead, free, or parked slot entries.
    /// Dropping a tombstone performs zero heap or TLS-pool work.
    #[inline]
    #[doc(hidden)] pub fn tombstone() -> Self {
        Node {
            id: NodeId(0),
            path: NodePath::empty(),
            key: NodeKey::NONE,
            handlers: crate::cold::Cold::NONE,
            cold: NodeColdSlot::NONE,
            vis: Visual::default(),
            taffy: rune_layout::SlotId(u32::MAX),
            epoch: 0,
            flags: NodeFlags(0),
            parent_idx: ParentIdx::NONE,
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: NodeTables::NO_HOVER_WITHIN,
            motion_idx: NodeTables::DEFAULT_MOTION,
            geom_flags: NodeGeomFlags::ZERO,
            layout_flags: NodeLayoutFlags::default(),
            lang_idx: NodeTables::NO_LANG,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn stacks_vertically(&self) -> bool {
        self.layout_flags.stacks_vertically()
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn stacks_forward_vertically(&self) -> bool {
        self.layout_flags.stacks_forward_vertically()
    }

    /// Whether this node carries a preset `El::transition` inline inside `layout_flags`.
    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_transition(&self) -> bool {
        self.layout_flags.has_inline_transition()
    }

    /// Explicit `El::transition` attached to this node: reads the 2-bit inline preset tag first,
    /// falling back to `NodeCold::transition` for custom transitions.
    #[inline(always)]
    #[doc(hidden)] pub fn transition(&self) -> Option<rune_motion::Transition> {
        self.layout_flags
            .inline_transition()
            .or_else(|| self.cold.get().and_then(|c| c.transition.as_deref().copied()))
    }

    /// Whether this node carries any inline transition preset or instant motion flag in
    /// `layout_flags`.
    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_cold(&self) -> bool {
        self.layout_flags.has_inline_cold()
    }

    /// Whether this node carries [`Anim::INSTANT`] `El::frame_motion` inline in `layout_flags`.
    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_frame_motion(&self) -> bool {
        self.layout_flags.has_inline_frame_motion()
    }

    /// Whether this node carries [`Anim::INSTANT`] `El::opacity_motion` inline in `layout_flags`.
    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_opacity_motion(&self) -> bool {
        self.layout_flags.has_inline_opacity_motion()
    }

    /// Explicit `El::frame_motion` attached to this node: reads the inline instant bit first,
    /// falling back to `NodeRare::frame_motion` for non-instant curves.
    #[inline(always)]
    #[doc(hidden)] pub fn frame_motion(&self) -> Option<Anim> {
        if self.layout_flags.has_inline_frame_motion() {
            debug_assert!(
                self.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.frame_motion.is_none()),
                "Node::frame_motion cannot be both inline-instant and boxed in NodeRare",
            );
            Some(Anim::INSTANT)
        } else {
            self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.frame_motion.as_deref().copied())
        }
    }

    /// Explicit `El::opacity_motion` attached to this node: reads the inline instant bit first,
    /// falling back to `NodeRare::opacity_motion` for non-instant curves.
    #[inline(always)]
    #[doc(hidden)] pub fn opacity_motion(&self) -> Option<Anim> {
        if self.layout_flags.has_inline_opacity_motion() {
            debug_assert!(
                self.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.opacity_motion.is_none()),
                "Node::opacity_motion cannot be both inline-instant and boxed in NodeRare",
            );
            Some(Anim::INSTANT)
        } else {
            self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.opacity_motion.as_deref().copied())
        }
    }

    /// Its hover track's curves: its own explicit `El::hover_motion`, else the inherited
    /// `El::hover_motion_within` pair, else a theme/token default (`El::token_hover_motion`).
    #[inline]
    #[doc(hidden)] pub fn hover_motion(&self, tables: &NodeTables) -> Option<(Anim, Anim)> {
        tables.node_hover_motion(self)
    }

    #[inline]
    #[doc(hidden)] pub fn epoch(&self) -> u32 {
        self.epoch
    }

    #[inline]
    #[doc(hidden)] pub fn has_live_range(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
            r.live.iter().any(|b| b.property == crate::live::Property::RangeValue)
        })
    }

    #[inline]
    #[doc(hidden)] pub fn has_help_cut_target(&self) -> bool {
        self.cold.get().is_some_and(|c| c.help_cut && c.rare.get().is_some_and(|r| r.help_cut_target.is_some()))
    }

    #[inline]
    #[doc(hidden)] pub fn has_live_geometry(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
            r.live.iter().any(|b| {
                !b.property.is_color()
                    && !b.property.is_shader_uniform()
                    && !matches!(
                        b.property,
                        crate::live::Property::Blur
                            | crate::live::Property::MotionBlur
                            | crate::live::Property::MotionBlurAffine
                            | crate::live::Property::Trim
                            | crate::live::Property::RangeValue
                            | crate::live::Property::IconProgress
                            | crate::live::Property::ConicAngle
                            | crate::live::Property::DashPhase
                            | crate::live::Property::EffectData(_)
                            | crate::live::Property::CutoutCircle(_)
                            | crate::live::Property::Opacity
                    )
            })
        })
    }

    /// Whether this node sets `El::aspect_fit` or a fitted anchored overlay (`anchored_fit`).
    #[inline]
    #[doc(hidden)] pub fn has_aspect_or_above_fit(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
            r.aspect_fit.is_some() || r.above.as_ref().is_some_and(|a| a.fit)
        })
    }

    /// Declared delegated accessibility text-action bitmask (`El::a11y_text_actions`).
    #[inline]
    #[doc(hidden)] pub fn a11y_text_actions(&self) -> crate::a11y::A11yTextActions {
        self.cold.get().and_then(|c| c.a11y.more.as_deref()).map_or(crate::a11y::A11yTextActions::EMPTY, |m| m.proxy.text_actions)
    }

    /// Whether this node attaches a per-element `El::on_a11y_text_action` handler.
    #[inline]
    #[doc(hidden)] pub fn has_a11y_text_action(&self) -> bool {
        self.handlers.get().and_then(|h| h.rare_get()).is_some_and(|r| r.on_a11y_text_action.is_some())
    }

    /// Whether this node is an unbound `text_input` opted into delegated accessibility text actions.
    #[inline]
    #[doc(hidden)] pub fn is_delegated_text_provider(&self) -> bool {
        self.input.as_deref().is_some_and(|inp| inp.access.is_none())
            && (self.a11y_text_actions().is_set() || self.has_a11y_text_action())
    }

    /// Whether this unbound `text_input` delegates at least one editing action (`ReplaceSelectedText`
    /// or `SetValue`) to `El::on_a11y_text_action`, clearing implicit read-only state.
    #[inline]
    #[doc(hidden)] pub fn delegates_a11y_text_edit(&self) -> bool {
        self.input.as_deref().is_some_and(|inp| inp.access.is_none())
            && self.a11y_text_actions().allows_edit()
            && self.has_a11y_text_action()
    }

    /// Whether its text is a secret: marked secure, redacted, or a secure field.
    #[inline]
    #[doc(hidden)] pub fn is_secure(&self) -> bool {
        let Some(ex) = self.cold.extra() else {
            return false;
        };
        ex.cold.get().is_some_and(|c| {
            c.a11y.secure
                || c.rare
                    .get()
                    .and_then(|r| r.input.as_deref())
                    .is_some_and(|i| i.edit.is_secure())
        }) || ex.text.as_ref().is_some_and(|t| t.spec.redacted)
    }
    /// Whether this node's laid-out text holds unmasked secret plaintext rather than plain
    /// non-secret text or a hidden bullet mask.
    ///
    /// Hidden secure fields and hidden secure labels hold only masked bullets (`'•'`) and return
    /// `false`. Revealed secure fields, revealed secure labels, and non-masked text inside a
    /// `.secure()` ancestor return `true` so external measurers and snapshots never see plaintext.
    #[doc(hidden)] pub fn has_unmasked_secret(&self) -> bool {
        (self.in_secure() || self.is_secure()) && self.has_unmasked_text_if_secure()
    }
    /// Assuming this node is secure (itself or via an ancestor), whether its laid-out text holds
    /// unmasked plaintext rather than a hidden bullet mask.
    #[doc(hidden)] pub fn has_unmasked_text_if_secure(&self) -> bool {
        let Some(spec) = self.text() else {
            return false;
        };
        if let Some(inp) = self.input.as_deref() {
            !inp.edit.is_masked()
        } else {
            !(spec.redacted && !spec.cold.secure_revealed && spec.cold.secure_concealed)
        }
    }
    /// Whether a press, hover or drag can go to this node itself.
    #[doc(hidden)] pub fn has_primary_handler(&self) -> bool {
        self.handlers.get().is_some_and(crate::el::Handlers::has_primary)
    }
    #[inline]
    fn cold_data(&self) -> &[crate::el::data::ElData] {
        self.cold.get().map_or(&[], |c| c.data.as_slice())
    }
    #[inline]
    #[doc(hidden)] pub fn focus_extra(&self) -> Option<&crate::el::data::FocusExtra> {
        crate::el::data::focus_extra(self.cold_data())
    }
    #[inline]
    #[doc(hidden)] pub fn press_visual_extra(&self) -> Option<crate::el::data::PressVisualExtra> {
        crate::el::data::press_visual_extra(self.cold_data())
    }
    #[inline]
    #[doc(hidden)] pub fn is_press_group(&self) -> bool {
        self.press_visual_extra().is_some_and(|p| p.press_group)
    }
    #[inline]
    #[doc(hidden)] pub fn is_group_press(&self) -> bool {
        self.press_visual_extra().is_some_and(|p| p.group_press)
    }
    #[inline]
    #[doc(hidden)] pub fn pressing_tracks_bounds(&self) -> bool {
        crate::el::data::has_pressing_tracks_bounds(self.cold_data())
    }
    /// Effective `[sx, sy]` press scale for this node, preferring dynamic `El::press_scale_inset`
    /// computed against the node's laid-out target box over static `El::press_scale_xy`.
    /// Rejects non-finite or non-positive dimensions (including `NaN` and `+INFINITY`).
    #[inline]
    #[doc(hidden)] pub fn press_scale_opt(&self, target: [f32; 4]) -> Option<[f32; 2]> {
        if let Some([dx, dy]) = self.press_visual_extra().and_then(|p| p.press_inset()) {
            let w = target[2] - target[0];
            let h = target[3] - target[1];
            if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && dx.is_finite() && dy.is_finite() {
                let rx = 1.0 - (2.0 * dx) / w;
                let ry = 1.0 - (2.0 * dy) / h;
                if rx.is_finite() && ry.is_finite() {
                    let sx = rx.clamp(0.01, 4.0);
                    let sy = ry.clamp(0.01, 4.0);
                    if sx != 1.0 || sy != 1.0 {
                        return Some([sx, sy]);
                    }
                }
            }
            return None;
        }
        self.handlers.get().and_then(crate::el::Handlers::press_scale_opt)
    }
    /// Whether this node has either static `El::press_scale` / `press_scale_xy` or dynamic
    /// `El::press_scale_inset`.
    #[inline]
    #[doc(hidden)] pub fn has_press_scale(&self) -> bool {
        self.handlers.get().is_some_and(crate::el::Handlers::has_press_scale)
            || self.press_visual_extra().is_some_and(|p| p.press_inset_bits.is_some())
    }
    /// Whether `El::press_scale_snap_reduced_motion(true)` is active on this node.
    #[inline]
    #[doc(hidden)] pub fn press_snap_reduced(&self) -> bool {
        self.press_visual_extra().is_some_and(|p| p.press_snap_reduced)
    }
    /// Whether `selector` names this node, as `Cx::layout` reads it: its key, its full path, or
    /// a key path such as `msg-42/body` (see `flight::selects`).
    #[doc(hidden)] pub fn named(&self, selector: &str) -> bool {
        self.path == selector || crate::flight::selects(selector, &self.path, self.key.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_tombstone_is_empty_and_drops_cleanly() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<Node>(), 104);
        let t = Node::tombstone();
        assert_eq!(t.id, NodeId(0));
        assert!(!t.in_secure());
        assert!(t.parent().is_none());
        assert_eq!(t.taffy, rune_layout::SlotId(u32::MAX));
        assert!(t.cold.is_empty());
        drop(t);
    }
}
