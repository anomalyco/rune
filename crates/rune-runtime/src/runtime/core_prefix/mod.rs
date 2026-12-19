//! `runtime_core_fields!`: one field list that generates `RuntimeCore` and the identical
//! `#[repr(C)]` prefix of `Runtime<S>`, their parts conversions and the compile-time layout
//! proof (`assert_prefix_layout`). `runtime.rs` expands it once, so every generated item and
//! field keeps its privacy in `runtime`.

macro_rules! runtime_core_fields {
    (
        $(
            $(#[doc = $doc:expr])*
            $(#[cfg($($cfg:tt)*)])*
            $(#[doc($($dh:tt)*)])*
            $vis:vis $name:ident : $ty:ty
        ),* $(,)?
    ) => {
        /// Non-generic retained tree, layout, scene, input, scroll, selection, and paint state
        /// forming the exact `#[repr(C)]` prefix of [`Runtime<S>`].
        #[repr(C)]
        #[doc(hidden)] pub struct RuntimeCore {
            $(
                $(#[doc = $doc])*
                $(#[cfg($($cfg)*)])*
                $(#[doc($($dh)*)])*
                $vis $name: $ty,
            )*
            #[doc(hidden)] pub _core_end: CoreEnd,
        }

        #[repr(C)]
        pub struct Runtime<S: 'static> {
            $(
                $(#[doc = $doc])*
                $(#[cfg($($cfg)*)])*
                $(#[doc($($dh)*)])*
                $vis $name: $ty,
            )*
            #[doc(hidden)] pub _core_end: CoreEnd,
            pub state: S,
            /// Called at the start of every frame with the clock (unless a resting timer's poll
            /// already stood for it) so background data and timers can update the tree before
            /// input routes. Queued input and event handlers then run; whenever a non-`live_only`
            /// handler runs, `poll` runs again at the same frame clock before the view commits,
            /// alternating with any input `poll` itself queues (`Tx::send_key`) up to 4 follow-up
            /// rounds so work queued in a turn never waits for the next mouse move or wake. Idle
            /// frames, animation-only frames, `Tx::live_only` handlers, layout observers, and apps
            /// without `poll` run no extra poll; call `Tx::request_poll` from a `live_only` handler
            /// or outside a frame when one is still needed. Return true when state changed.
            pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
            /// Called for keys unhandled by the focused control; return true to consume it.
            pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
            #[doc(hidden)] pub hooks: RuntimeHooks<S>,
        }

        impl<S: 'static> Runtime<S> {
            /// Builds a `Runtime<S>` from an initialized `RuntimeCore` and its `S`-dependent tail
            /// fields. Generated from the shared field list as an exhaustive struct literal so
            /// adding any field without initializing it is a compile error.
            #[doc(hidden)] pub fn from_core(core: RuntimeCore, state: S, view: fn(&S, &mut Cx<S>) -> El) -> Self {
                Self::from_parts(core, state, None, None, RuntimeHooks::new(view))
            }

            #[doc(hidden)] pub fn from_parts(
                core: RuntimeCore,
                state: S,
                poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
                on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
                hooks: RuntimeHooks<S>,
            ) -> Self {
                assert_prefix_layout::<S>();
                Self {
                    $(
                        $(#[cfg($($cfg)*)])*
                        $name: core.$name,
                    )*
                    _core_end: core._core_end,
                    state,
                    poll,
                    on_key,
                    hooks,
                }
            }

            /// [`Self::from_parts`] built in its heap allocation, initializing the [`RuntimeCore`]
            /// prefix in place via [`RuntimeCore::init_at`] and moving the state from its own box:
            /// neither `S`, `RuntimeCore`, nor `Runtime<S>` passes by value through `S`-generic
            /// stack frames, where an unoptimised build gives every by-value move its own slot (a
            /// large state overflowed 1 MB main-thread stacks on Windows and iOS).
            #[allow(unsafe_code)]
            #[doc(hidden)] pub fn boxed_from_parts(
                viewport: (f32, f32),
                env: Env,
                text: TextSystem,
                state: Box<S>,
                poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
                on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
                hooks: RuntimeHooks<S>,
            ) -> Box<Self> {
                assert_prefix_layout::<S>();
                // Every field below is written: a field added to `Runtime<S>` fails this pattern.
                #[allow(dead_code)]
                fn every_field_is_written<S: 'static>(rt: Runtime<S>) {
                    let Runtime {
                        $(
                            $(#[cfg($($cfg)*)])*
                            $name: _,
                        )*
                        _core_end: _,
                        state: _,
                        poll: _,
                        on_key: _,
                        hooks: _,
                    } = rt;
                }
                let mut rt = Box::<Self>::new_uninit();
                let p = rt.as_mut_ptr();
                // Initialize `RuntimeCore` in place BEFORE `Box::into_raw(state)` so an unwind
                // inside `RuntimeCore::init_at` still drops `state` and frees the uninit `rt` box.
                // SAFETY: `p` is a fresh, aligned allocation for one `Runtime<S>`. Its `#[repr(C)]`
                // prefix is laid out identically to `RuntimeCore` up to `size_of::<RuntimeCore>()`
                // (`assert_prefix_layout`), so `p.cast::<RuntimeCore>()` is valid for writes and
                // properly aligned for `RuntimeCore`.
                unsafe {
                    RuntimeCore::init_at(p.cast::<RuntimeCore>(), viewport, env, text);
                }
                let state = Box::into_raw(state);
                // SAFETY: `RuntimeCore::init_at` initialized every core field and `_core_end` in
                // `[0, size_of::<RuntimeCore>())`, and every tail field starts at or past
                // `size_of::<RuntimeCore>()` (`assert_prefix_layout`), so the tail writes below
                // initialize the remaining fields without overlap. `state` came from
                // `Box::into_raw`: its bytes are copied out once and its allocation freed as
                // `MaybeUninit<S>`, without dropping the `S` now owned by the runtime. Nothing in
                // this block can panic part-way.
                unsafe {
                    std::ptr::addr_of_mut!((*p).state).copy_from_nonoverlapping(state, 1);
                    drop(Box::from_raw(state.cast::<std::mem::MaybeUninit<S>>()));
                    std::ptr::addr_of_mut!((*p).poll).write(poll);
                    std::ptr::addr_of_mut!((*p).on_key).write(on_key);
                    std::ptr::addr_of_mut!((*p).hooks).write(hooks);
                    rt.assume_init()
                }
            }

            #[allow(clippy::type_complexity)]
            #[doc(hidden)] pub fn into_parts(
                self,
            ) -> (
                RuntimeCore,
                S,
                Option<fn(&mut S, f64, &mut Tx) -> bool>,
                Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
                RuntimeHooks<S>,
            ) {
                let core = RuntimeCore {
                    $(
                        $(#[cfg($($cfg)*)])*
                        $name: self.$name,
                    )*
                    _core_end: self._core_end,
                };
                (core, self.state, self.poll, self.on_key, self.hooks)
            }

            /// Swaps this runtime's non-state parts (`RuntimeCore` prefix, `poll`, `on_key`, and
            /// `hooks`) with another window's parts while keeping `self.state` in place.
            #[doc(hidden)] pub fn swap_parts(
                &mut self,
                core: &mut RuntimeCore,
                poll: &mut Option<fn(&mut S, f64, &mut Tx) -> bool>,
                on_key: &mut Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
                hooks: &mut RuntimeHooks<S>,
            ) {
                $(
                    $(#[cfg($($cfg)*)])*
                    std::mem::swap(&mut self.$name, &mut core.$name);
                )*
                std::mem::swap(&mut self.poll, poll);
                std::mem::swap(&mut self.on_key, on_key);
                std::mem::swap(&mut self.hooks, hooks);
            }
        }

        #[inline(always)]
        #[doc(hidden)] pub const fn assert_prefix_layout<S: 'static>() {
            const {
                assert!(std::mem::size_of::<CoreEnd>() == 0);
                assert!(std::mem::align_of::<RuntimeCore>() <= 16);
                $(
                    $(#[cfg($($cfg)*)])*
                    assert!(std::mem::offset_of!(Runtime<S>, $name) == std::mem::offset_of!(RuntimeCore, $name));
                )*
                assert!(std::mem::offset_of!(Runtime<S>, _core_end) == std::mem::offset_of!(RuntimeCore, _core_end));
                assert!(std::mem::size_of::<RuntimeCore>() == std::mem::offset_of!(RuntimeCore, _core_end));
                assert!(std::mem::offset_of!(Runtime<S>, state) >= std::mem::size_of::<RuntimeCore>());
                assert!(std::mem::offset_of!(Runtime<S>, poll) >= std::mem::size_of::<RuntimeCore>());
                assert!(std::mem::offset_of!(Runtime<S>, on_key) >= std::mem::size_of::<RuntimeCore>());
                assert!(std::mem::offset_of!(Runtime<S>, hooks) >= std::mem::size_of::<RuntimeCore>());
                assert!(std::mem::align_of::<Runtime<S>>() >= std::mem::align_of::<RuntimeCore>());
            }
        }
    };
}

#[doc(hidden)] pub mod split;

pub(super) use runtime_core_fields;
