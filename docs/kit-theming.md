# Theming and Sizing `rune-kit-core`

A guide to building a custom `Kit` (colours, elevation, typography, radii, and per-control sizing) on `rune-kit-core` / `rune-kit` without reading widget source.

Everything below applies to both `rune_kit_core` and the `rune_kit` re-export facade (they share the same `Kit` type).

## 1. `Color` is linear light

`rune::Color { r, g, b, a }` stores **linear sRGB** channels (`0.0..=1.0` for SDR, extended-range outside `[0, 1]` for wide-gamut Display P3) with straight alpha. Passing raw sRGB floats or `byte as f32 / 255.0` directly into `Color { r, g, b, a }` washes colours out with no compiler warning.

Use the sRGB or perceptual constructors when entering colours from a design spec:

| Constructor | Input | Notes |
|---|---|---|
| `Color::srgb(0x1e2030)` | Packed 24-bit sRGB `0xRRGGBB` | Opaque (`a = 1.0`), decoded to linear sRGB. |
| `Color::srgba(0x1e2030cc)` | Packed 32-bit sRGB `0xRRGGBBAA` | Straight alpha, decoded to linear sRGB. |
| `Color::srgb_u8(30, 32, 48)` | 8-bit sRGB `(r, g, b)` | Opaque (`a = 1.0`). |
| `Color::srgba_u8(30, 32, 48, 204)` | 8-bit sRGB `(r, g, b, a)` | Straight 8-bit alpha. |
| `rune::color::hex("#1e2030")` | `"#rgb"`, `"#rrggbb"`, or `"#rrggbbaa"` | Returns `Option<Color>`, decoded from sRGB. |
| `rune::oklch(l, c, h)` / `oklcha(l, c, h, a)` | OKLCH (`l` in `0..=1`, `c >= 0`, `h` in degrees) | Use `oklch_mapped` for CSS Color 4 chroma gamut mapping, or `oklch_wide` for Display P3. |
| `Color::p3(r, g, b)` / `Color::p3a(r, g, b, a)` | Display P3 (sRGB transfer curve) | Extended-range linear sRGB for `App::wide_color(true)`. |
| `Color::BLACK`, `Color::WHITE`, `Color::TRANSPARENT` | Constants | Endpoints (`0.0` and `1.0`) are identical in linear and sRGB. |

Common colour helpers: `.alpha(a)` (replaces alpha), `.mix(other, t)` (linear interpolation), `.mix_premul(other, t)` (premultiplied alpha fade), `.brightness(factor)` (CSS-like sRGB brightness scale), `.luminance()` (WCAG relative luminance), `.contrast(other)` (WCAG 2 contrast ratio in `1.0..=21.0`), and `.hex()` (`#rrggbbaa` sRGB string).

### Translucent tokens and blend mode

Rune windows blend in sRGB by default (`App::srgb_blend(true)`), matching CSS and Figma. If an app switches to linear-light blending (`App::srgb_blend(false)`), translucent colours look different unless re-solved over their backdrop with `rune::theme::for_blend(color, backdrop)`:

- `Kit::from_palette` sets `kit.blend_over = Some(bg)` and resolves translucent tokens (`border_*`, `hover`, `pressed`) via `for_blend`.
- `Kit::alpha(c, a)` and `Kit::on(c, backdrop)` leave `c` unchanged under sRGB blending and re-solve it under linear blending when `blend_over` is `Some`.
- Straight-alpha overlay tokens (`submit_highlight`, `submit_hover`, `contrast_hover`, `contrast_pressed`, `depth_top`, `depth_bottom`) are stored raw and painted through `Kit::on` over the surface they sit on.

## 2. Building a `Kit` for a brand

There are three ways to construct a `Kit`:

1. **`Kit::from_palette` / `Kit::from_palette_focus` (recommended starting point).** Pass three opaque colours (`PaletteSeed { bg, fg, accent }`) and pin any brand tokens you need afterwards.
2. **`Kit::neutral(dark)` + struct update syntax.** Start from Rune's neutral palette and override specific fields (`Kit { radius, metrics, ..Kit::neutral(dark) }`). Struct update syntax stays forward-compatible when new fields are added to `Kit`.
3. **Full custom `Kit { .. }` (for a full token spec).** Populate every field of `Palette`, `Elevation`, `Type`, `Radius`, `Motion`, and `Glyphs` (see `themes/opencode/src/lib.rs` for a complete theme backed by JSON tokens).

### What `Kit::from_palette` derives (and what happens when you pin tokens after it)

`Kit::from_palette(PaletteSeed { bg, fg, accent })` calls `Kit::from_palette_focus(seed, PaletteFocus::Blue)`:

- **Appearance:** sets `dark = fg.luminance() > bg.luminance()`.
- **Tint preservation:** derived neutrals (`layer_01`–`layer_04`, opaque borders, muted/faint text) keep the OKLab hue and chroma of whichever of `bg` and `fg` is more chromatic, so warm or cool brand palettes stay tinted.
- **Surfaces:** `page = bg_base = bg_deep = bg`. Layers step OKLab lightness away from `bg` (`+0.04, +0.07, +0.10, +0.13` in dark from a floor of `L = 0.145` ≈ `#0a0a0a` so pure black still gets visible layers; `-0.02, -0.045, -0.065, -0.10` in light).
- **Buttons & accent:** `bg_button_neutral = layer_01`; `bg_contrast = bg_inverse = bg_icon_button_contrast = fg`; `text_contrast = text_inverse = submit_fg = submit_icon = bg`; `bg_accent = text_accent = icon_accent = accent`.
- **Text & icon ramps:** `text_muted` / `icon_muted` (held to `4.5:1`) and `text_faint` / `icon_faint` (held to `3.0:1`) interpolate **OKLab lightness** from `bg` toward `fg` while keeping the `[a, b]` hue and chroma of the more chromatic seed (`bg` or `fg`), then clamp via `legible_on_all` across `[bg_base, bg_deep, layer_01]`.
- **Borders & states:** `border_muted` (`fg` @ 8%), `border_base` (`fg` @ 11% dark / 10% light), `border_strong` (`fg` @ 20%), `hover` (`fg` @ 6% dark / 5% light), `pressed` (`fg` @ 10% dark / 8% light), `contrast_hover` (`bg` @ 10%), `contrast_pressed` (`bg` @ 20%), `scrim` (`black` @ 30%).
- **Focus ring:** `PaletteFocus::Blue` (a neutral blue, **not** `accent`). Use `Kit::from_palette_focus` with `PaletteFocus::Accent`, `PaletteFocus::Ink`, or `PaletteFocus::Custom(cx.focus_color())` to change it.
- **Status colours:** keeps neutral `fg`/`icon` hues and derives tinted `bg` (12% OKLab mix) and `border` (35% OKLab mix) from the base surface.
- **Elevation rings:** sets `kit.ring = Some(|c| c.border_base)` so zero-blur elevation rings automatically re-resolve to `c.border_base` at paint time even if you override `c.border_base` later.

**Pinning tokens after `from_palette`:**

- Direct mutations like `k.c.layer_01 = …` or `k.c.text_muted = …` do **not** re-derive other tokens (e.g., changing `layer_01` does not automatically update `bg_button_neutral`, and pinning `text_muted` does not automatically re-clamp its contrast).
- Call `k.legible_text()` (or `k.legible_text_on(&surfaces)`) **after** pinning colours and after `k.increased_contrast()`. Any text token or `TextRole` that already passes its floor (`4.5:1` body / `3.0:1` faint, or `7.0:1` / `4.5:1` under `increased_contrast()`) is left untouched; any that falls short moves in OKLab along its hue until it passes across all surfaces at once.
- Call `k.text_short_of_floor()` in a unit test to verify no text token or role drops below its contrast floor without mutating your palette.
- Set `k.elevation = k.elevation.with_input(vec![])` if you want flat bordered inputs with no box-shadow (when `input` is unset, fields fall back to `k.elevation.button_neutral`).

### Scoping a theme with `KitTheme`

Wrap your theme builder in `KitTheme::new(|env: &KitEnv| ...)` so it reacts to dark/light mode, blend mode, system increased contrast, text scale, hour cycle, and touch posture, caching up to four recent `KitEnv` snapshots:

- Store `KitTheme` in app state and scope it with `cx.with_kit(&state.theme, |cx| ...)` (from `rune_kit_core::KitCx`).
- Inside views, call `let k = cx.kit();`.
- `KitTheme::new` automatically forwards `env.hour_cycle` and `env.touch_controls` onto the built `Kit` when the builder leaves them unset. Following `env.increased_contrast` and `env.text_scale` is opt-in inside the closure.
- Third-party component libraries can attach custom typed tokens via `KitExt` (`kit.with_ext(MyTokens { .. })` / `theme.with_ext(...)` / `kit.ext::<MyTokens>()`).

### Complete example: dark/light brand theme with 32 pt controls

```rust
use rune::Color;
use rune_kit_core::{
    ButtonMetrics, BySize, FieldMetrics, IconButtonMetrics, Kit, KitEnv, KitTheme,
    PaletteFocus, PaletteSeed, Radius, SwitchLook,
};

pub fn brand_theme() -> KitTheme {
    KitTheme::new(|env: &KitEnv| build_kit(env))
}

pub fn build_kit(env: &KitEnv) -> Kit {
    let (bg, fg, accent, raised, button_bg, primary_bg, primary_fg) = if env.dark {
        (
            Color::srgb(0x161822), // bg_base / page / inputs
            Color::srgb(0xe6e9f4), // text_base
            Color::srgb(0x7aa2f7), // accent
            Color::srgb(0x1f2335), // layer_01 (dialogs, toasts, compact popups)
            Color::srgb(0x272c42), // bg_button_neutral (secondary buttons)
            Color::srgb(0x7aa2f7), // bg_contrast (primary buttons)
            Color::srgb(0x11131c), // text_contrast
        )
    } else {
        (
            Color::srgb(0xffffff),
            Color::srgb(0x1c2033),
            Color::srgb(0x2f5ee5),
            Color::srgb(0xf4f6fb),
            Color::srgb(0xe9edf6),
            Color::srgb(0x2f5ee5),
            Color::srgb(0xffffff),
        )
    };

    let mut k = Kit::from_palette_focus(
        PaletteSeed { bg, fg, accent },
        PaletteFocus::Accent,
    );

    // Pin specific brand roles after derivation.
    k.c.layer_01 = raised;
    k.c.bg_button_neutral = button_bg;
    // `ButtonVariant::Contrast` reads `bg_contrast`/`text_contrast`; `ButtonVariant::Submit`
    // and `IconButtonVariant::{Contrast, Submit}` read `bg_icon_button_contrast`/`submit_*`.
    k.c.bg_contrast = primary_bg;
    k.c.text_contrast = primary_fg;
    k.c.icon_contrast = primary_fg;
    k.c.bg_icon_button_contrast = primary_bg;
    k.c.submit_fg = primary_fg;
    k.c.submit_icon = primary_fg;
    k.radius = Radius { xs: 2.0, sm: 4.0, md: 6.0, lg: 8.0, xl: 12.0 };

    // Resize Regular buttons, icon buttons, and fields to 32 pt.
    let btn = |height, padding_x, radius, icon| ButtonMetrics { height, padding_x, radius, icon };
    k.metrics.button = Some(BySize {
        mini: btn(24.0, 8.0, k.radius.sm, 12.0),
        small: btn(28.0, 10.0, k.radius.sm, 14.0),
        regular: btn(32.0, 12.0, k.radius.md, 16.0),
        large: btn(36.0, 16.0, k.radius.lg, 16.0),
        extra_large: btn(40.0, 18.0, k.radius.xl, 18.0),
    });
    let ib = |size, radius, icon| IconButtonMetrics { size, radius, icon };
    k.metrics.icon_button = Some(BySize {
        mini: ib(24.0, k.radius.sm, 12.0),
        small: ib(28.0, k.radius.sm, 14.0),
        regular: ib(32.0, k.radius.md, 16.0),
        large: ib(36.0, k.radius.md, 16.0),
        extra_large: ib(40.0, k.radius.lg, 18.0),
    });
    k.metrics.field = Some(FieldMetrics {
        height: 32.0,
        large_height: 36.0,
        padding_x: 10.0,
        ..FieldMetrics::kit(&k)
    });
    k.metrics.switch_look = Some(SwitchLook { track_border: 1.0, ..SwitchLook::flat(&k) });

    // Form controls fill their container width unless given an explicit .width(...).
    k = k.with_fill_fields(true);

    // Optional OS accessibility adaptations: apply metrics before with_text_scale,
    // and call legible_text() after increased_contrast().
    if env.increased_contrast {
        k = k.increased_contrast();
    }
    if env.text_scale != 1.0 {
        k = k.with_text_scale(env.text_scale);
    }
    k.legible_text()
}
```

## 3. `Palette` roles: what each field paints

### Surfaces

| Field | What it paints |
|---|---|
| `page` | Window / page background (`NavigationStack` body, `AnsiLog` palette, app root). |
| `bg_base` | Base control & editor background: boxed `TextInput`, `TextArea`, `Select` (`Field`), `Combobox` trigger, `Table` cells & sticky header, `Accordion` headers, `SegmentedControl` active indicator, `RadioItem` unchecked default (`RadioSurface::Base`), `CodeEditor`, `AnsiLog` container, `NavigationStack` bar. |
| `bg_deep` | Recessed chrome: `SplitView` backdrop, lifted dragged `SidebarRow` (`over(c.pressed, c.bg_deep)`), `TabStrip` band, `WindowTitlebar`, `MediaViewer` matte, `Timeline` locked lanes (at 45% alpha), `SegmentedLook::recessed` track (dark). |
| `layer_01` | Raised surfaces: `Dialog` panel, `Toast` surface, compact `Menu` / `Select` listbox / `Tooltip` (`Compact` & `Large`) surfaces, `FindBar`, `Accordion` expanded body, `SegmentedControl` track groove, `RadioItem` unchecked fill under `RadioSurface::Layer1`, `Markdown` code-block fill, `ImageZoom` preview bar & stage backdrop. (`Card` has no fill; `Popover` uses `surface_raised`.) |
| `layer_02` | Elevated surface step 2: neutral `Badge`, neutral `Callout`, `ButtonVariant::Loading`, rich `TextInput` code-block fill, `NumberPad` keys, `SegmentedLook::recessed` indicator (dark) / track (light). |
| `layer_03` | Elevated surface step 3: subtle `Badge`, `Keybind` keycap fill, `Slider` / `RangeSlider` track, rich `TextInput` inline code fill, `Markdown` blockquote rule, `Timeline` neutral clips. (`Markdown` inline code uses `k.alpha(c.text_base, 0.08)`.) |
| `layer_04` | Highest neutral fill: unchecked compact and web `Switch` track. |
| `bg_button_neutral` | Resting fill of `ButtonVariant::Neutral`, `Danger`, `Warning`, and `IconButtonVariant::Neutral`. |
| `bg_contrast` | Resting fill of `ButtonVariant::Contrast` (primary action) and selected `DatePicker` days. |
| `bg_icon_button_contrast` | Resting fill of `ButtonVariant::Submit`, `IconButtonVariant::Contrast`, and `IconButtonVariant::Submit`. |
| `bg_accent` | Accent fills: checked `Switch` track, filled `Slider` / `RangeSlider` bar, checked `RadioItem`, accent `Badge`, `Sidebar` unread dots, `Dock` drop preview, `SplitView` / `TabStrip` indicators. |
| `bg_inverse` | Inverse surface token (not read by built-in widgets; available for custom inverse surfaces alongside `text_inverse` / `icon_inverse`). |

### Submit and contrast icon-button tokens

`submit_highlight`, `submit_hover`, `submit_fg`, and `submit_icon` style `ButtonVariant::Submit`, `IconButtonVariant::Contrast`, and `IconButtonVariant::Submit` (top sheen gradient, hover overlay painted via `Kit::on`, label ink, and icon ink). Both `IconButtonVariant::Contrast` and `IconButtonVariant::Submit` share this skin rather than reading `bg_contrast` or `icon_contrast`.

### Text levels and `Kit::roles` (`TextRoles`)

| Field | What it paints |
|---|---|
| `text_base` | Primary body text, labels (`Field`, `RadioItem`, `Slider`), neutral/outline/ghost button text (and `IconButtonVariant::Neutral`/`Outline`/`Ghost` glyphs), typed text in inputs, `Table` & `ListRow` titles, `Card` title, `Toast` title. |
| `text_muted` | Secondary copy: `Field` prefix/suffix help text, descriptions (`ListRow`, `RadioItem`, `Card`, `Toast`), inactive `SegmentedControl` segments, neutral/subtle `Badge` & `Keybind` labels, `ButtonVariant::GhostMuted`, disabled `Slider` / `RadioItem` labels. |
| `text_faint` | Tertiary / hint text: input & select **placeholder** text (via `Kit::field_placeholder_color`), compact `Switch` labels, line numbers / gutters, `Keybind` ghost variant, `ButtonVariant::GhostFaint`, `Card` dash placeholder. |
| `text_contrast` | Text on `bg_contrast` (`ButtonVariant::Contrast`, accent `Badge`, selected `DatePicker` day). |
| `text_accent` | Links (`Link`, `Markdown`, rich text inputs) and accent text highlights. Also drives `Kit::selection()` (`k.alpha(c.text_accent, 0.3)`), the text selection highlight in inputs, and `Table` selected row tints. |
| `text_inverse` | Inverse text token (not read by built-in widgets; available for custom inverse surfaces). |

**Semantic text role overrides (`k.roles: TextRoles`):** every field is `Option<Color>` and falls back to `Palette` when `None`:

- `roles.meta` → `c.text_muted`
- `roles.link` → `c.text_accent`
- `roles.code` → `c.text_base` via `k.role_color(TextRole::Code)` (inherits surrounding text in `Markdown` and rich `TextInput` when `None`)
- `roles.added` → `c.success.icon`
- `roles.removed` → `c.danger.icon`
- `roles.error` → `c.danger.fg`

### Icons

| Field | What it paints |
|---|---|
| `icon_base` | Primary icons: selected `Select` leading icon, compact `MenuItem` checkmarks, `Link` icons, `IconButtonVariant::GhostMuted` hover/pressed/active glyph, `Card` default accent rule & title icon, `Toast::icon`. (`IconButtonVariant::Neutral`, `Outline`, and `Ghost` read `text_base`.) |
| `icon_muted` | Secondary icons: `Select` chevron & placeholder leading icon, `Field` info glyph, `ListRow` disclosure caret, `IconButtonVariant::GhostMuted` / `GhostDanger` resting glyph, `ButtonVariant::GhostMuted`, `Loader`, `ProgressCircle`. |
| `icon_faint` | Tertiary icons: `ButtonVariant::GhostFaint`, `NumberField` steppers, `DatePicker` / `TimeField` quiet icons, `Sidebar` quiet icons. |
| `icon_contrast` | `0.5 pt` inset ring on a selected `RadioItem`'s inner dot (drawn when `RadioLook::dot_depth` is `true`). |
| `icon_accent` | Accent icons (`Link`, `Chart`, `Timeline`, `NodeGraph`). |
| `icon_inverse` | Inverse icon token (not read by built-in widgets; available for custom inverse surfaces). |

### Borders and focus

| Field | What it paints |
|---|---|
| `border_muted` | `SplitPane` divider at rest, `ButtonVariant::Outline` / `IconButtonVariant::Outline` 1 pt inset ring, `ButtonVariant::Loading` 0.5 pt ring, `Markdown` code-block border, `AnsiLog` / `Timeline` dividers, `DescriptionList` separators. |
| `border_base` | `Divider` rule, `Accordion`, `Badge`, `Callout`, `Slider` knob, `SegmentedControl` track ring, `Dialog` (when `DialogMetrics::border_width > 0`), `FindBar`, `ShortcutRecorder`, and `Kit::from_palette` elevation rings (`kit.ring`). |
| `border_strong` | Emphasized borders: `RadioItem` ring, `SegmentedControl` active indicator ring, `ScrollOverflow`, rich `TextInput` quote bar, high-contrast `Badge`. |
| `border_focus` | Keyboard focus rings (`Kit::focus_ring`), focused `TextInput` / `TextArea` / `Select` (`Field`) outline, active `SplitPane` divider, `Sortable` drop target. |

### Interaction overlays, scrim, sheen, and knobs

| Field | What it paints |
|---|---|
| `hover` | Translucent pointer-hover wash painted over resting surfaces (`Button`, `IconButton`, `TextInput`, `ListRow`, `Table`, `Menu`, `Select`, `SegmentedControl`, `Slider` knob, unchecked `Switch` / `RadioItem`). |
| `pressed` | Translucent active/pressed wash (replaces `hover` while held via `press_over`); also the default selected row fill in `ListRow` and `Menu` (override per menu or via `MenuMetrics::selected_fill`; `PopupRowMetrics::selected_fill` defaults to `None` / transparent). |
| `contrast_hover` | Hover wash on `ButtonVariant::Contrast`, checked `Switch`, checked `RadioItem`, and selected `DatePicker` days (painted via `Kit::on`). |
| `contrast_pressed` | Press wash on `ButtonVariant::Contrast`, `ButtonVariant::Submit`, `IconButtonVariant::Contrast` / `Submit`, and selected `DatePicker` days (painted via `Kit::on`; checked `Switch` and `RadioItem` use only `contrast_hover`). |
| `scrim` | Modal backdrop overlay behind `Dialog`, `Drawer`, `Sheet`, and `SplitPane` overlay mode when `.overlay_scrim(k.c.scrim)` is passed. |
| `depth_top` / `depth_bottom` | Vertical depth sheen gradient on raised `Switch` and `RadioItem` knobs (disabled by `Switch::flat()` / `SwitchLook::flat` / `RadioLook::flat`). |
| `white` / `black` | Opaque white/black anchors used by `Kit::light(a)`, `Kit::light_on(a, bg)`, and `Kit::dark_a(a)`. |
| `knob` / `knob_on` | `Slider` / `RangeSlider` knob (`knob`), compact `Switch` knob (`knob` off, `knob_on` on), and `RadioItem` inner dot (`knob_on`). |

### Button and `IconButton` variant mapping

| `ButtonVariant` | Fill | Label & icon ink | Shadow / ring | Hover / press overlay |
|---|---|---|---|---|
| `Neutral` (default) | `bg_button_neutral` | `text_base` | `elevation.button_neutral` | `hover` / `pressed` |
| `Contrast` (primary) | `bg_contrast` + white top sheen | `text_contrast` | `elevation.button_contrast` | `contrast_hover` / `contrast_pressed` |
| `Submit` | `bg_icon_button_contrast` + `submit_highlight` sheen | `submit_fg` (`submit_icon` on `IconButton`) | `elevation.button_contrast` | `submit_hover` / `contrast_pressed` |
| `Outline` | Transparent | `text_base` | `1 pt` inset `border_muted` | `hover` / `pressed` |
| `Danger` | `bg_button_neutral` | `danger.fg` | `elevation.button_neutral` | `hover` / `pressed` |
| `Warning` | `bg_button_neutral` | `warning.fg` | `elevation.button_neutral` | `hover` / `pressed` |
| `Ghost` | Transparent | `text_base` | None | `hover` / `pressed` |
| `GhostMuted` | Transparent | `text_muted` / `icon_muted` | None | `hover` / `pressed` |
| `GhostFaint` | Transparent | `text_faint` / `icon_faint` | None | `hover` / `pressed` |
| `Loading` | `layer_02` | `text_base` | `0.5 pt` inset `border_muted` | Transparent (not dimmed) |

Notes:
- Secondary (`Neutral`) buttons have no separate text token — they read `text_base`.
- `Contrast` and `Submit` hover states are always overlays (`contrast_hover` / `submit_hover`) composited over the base fill. To replace fill, hover, press, sheen, or ink for a specific button (e.g. a filled danger button or custom primary hover colour), use `Button::skin(ButtonSkin::for_variant(&k, ...))` or `Button::skin_with(|skin| ...)`.
- `IconButtonVariant::Contrast` uses the same skin as `IconButtonVariant::Submit` (`bg_icon_button_contrast` fill, `submit_highlight` sheen, `submit_hover`, `contrast_pressed`, `submit_icon` glyph) rather than `bg_contrast` / `icon_contrast`.
- `IconButtonVariant` also provides `Danger` (`danger.bg` fill + `1 pt` `danger.border` ring + `danger.fg` icon) and `GhostDanger` (transparent + `icon_muted` at rest, switching to `danger.bg` + `danger.fg` on hover/press). Theme active toggle `IconButton`s globally via `k.metrics.icon_button_look` (`IconButtonLook`).

### Status colours (`StateColors`)

`success`, `warning`, `danger`, and `info` each carry `StateColors { bg, fg, border, icon }`:

- `bg`: tinted banner/pill surface (`Callout`, `Badge`, `IconButtonVariant::Danger`, `IconButtonVariant::GhostDanger` hover/press, invalid unchecked `RadioItem`). (`Toast` fills with `layer_01`, not status colours.)
- `fg`: status text (`Callout`, `Badge`, `Field::error`, invalid `TextInput` / `Select` outline and `Kit::invalid_text` text/caret, `ButtonVariant::Danger` / `Warning`).
- `border`: status outline (`Callout`, `Badge`, `IconButtonVariant::Danger`).
- `icon`: status glyphs, diff markers (`TextRole::Added` / `Removed`), `CopyButton` confirmation check, `Chart` / `CodeEditor` markers.

### Older "standard" appearance tokens

`Palette` retains tokens from the older `@opencode/ui` token set that a few components still read (particularly `.standard()` appearances and `Checkbox` / `Progress` / `Skeleton` / `Popover` / `Table` / `Spinner`):

| Group | Tokens | Primary consumers |
|---|---|---|
| Surfaces | `surface_base`, `surface_weak`, `surface_hover`, `surface_raised`, `surface_raised_base`, `surface_raised_hover`, `surface_float`, `surface_disabled` | `Progress` track & `Skeleton` (`surface_base`), `Checkbox` checked fill (`surface_weak`), `Popover` / standard `Menu` (`surface_raised`), standard `Badge` (`surface_raised_base`), standard `Tooltip` (`surface_float`), `List`, `Switch::standard()`. |
| Borders | `border_weak`, `border_hover`, `border_active`, `border_disabled`, `std_border` | `Table` rules (`border_weak`), `Checkbox` unchecked (`border_weak`) & checked (`std_border`), `Progress` fill & `Toast` countdown bar (`border_active`), `Popover` & `Menu` border (`std_border` @ 50%), `Switch::standard()`. |
| Text & icons | `text_strong`, `text_weak`, `text_invert_strong`, `icon_weaker`, `std_text`, `std_icon`, `std_icon_invert`, `std_icon_strong` | `Chart` axes (`text_weak`), standard `Tooltip` (`text_invert_strong`), `Accordion` / `Collapsible` chevron (`icon_weaker`), `Checkbox` mark (`std_icon`), label & description (`std_text`), `Switch::standard()` label & description and compact `Switch` description (`std_text`), `Spinner` (`std_text`), `Badge::standard()`, `Collapsible`. |

`Kit::from_palette` derives all of these automatically from `bg`, `fg`, and `accent`. You only need to touch them if you are overriding `Checkbox` (or set `k.metrics.checkbox` directly), `Progress`, `Skeleton`, `Table` rules, `Spinner`, or `.standard()` widget variants.

## 4. Sizing, `k.metrics`, and layout switches

### Built-in sizes per `ControlSize`

`ControlSize` has five tiers: `Mini`, `Small`, `Regular`, `Large`, `ExtraLarge`. Watch the default tier per control:

- `Button`, `IconButton`, `Slider`, `RangeSlider` default to **`ControlSize::Regular`**.
- `Switch` (compact) defaults to **`ControlSize::Mini`** (matching macOS System Settings' `NSSwitch`).
- `Select` defaults to **un-sized** (`None`): `SelectAppearance::Inline` is fixed at `24 pt` and `SelectAppearance::Field` is fixed at `28 pt` (scaled by `k.text_scale()`). Passing `.control_size(size)` makes `Select` read its height from `k.metrics.button.<size>.height` (falling back to `ButtonMetrics::kit(&k)` when unset).

| Control / metric | `Mini` | `Small` | `Regular` | `Large` | `ExtraLarge` | Source |
|---|---|---|---|---|---|---|
| `ButtonMetrics::kit(&k)` (`h`, `px`, `radius`, `icon`) | `16, 8, sm, 12` | `20, 10, sm, 14` | `24, 12, md, 16` | `28, 14, lg, 16` | `36, 18, xl, 16` | `k.metrics.button` (`BySize`) |
| `IconButtonMetrics::kit(&k)` (`size`, `radius`, `icon`) | `16, sm, 12` | `20, sm, 16` | `24, md, 16` | `28, md, 16` | `36, lg, 18` | `k.metrics.icon_button` (`BySize`) |
| `SwitchMetrics::NS_SWITCH` (`w×h`, `knob`, `inset`) | `36×16, 21×14, 1` | `44×20, 26×16, 2` | `54×24, 32×20, 2` | `64×28, 38×24, 2` | `80×36, 48×30, 3` | `k.metrics.switch` (`BySize`) |
| `Slider` / `RangeSlider` (`h`, `knob_d`, `track_h`) | `16, 12, 3` | `20, 14, 4` | `24, 18, 4` | `28, 20, 5` | `36, 24, 6` | Fixed in `slider.rs`; default width `180.0` pt |
| `Select` (with `.control_size(...)`) | `button.mini.height` | `button.small.height` | `button.regular.height` | `button.large.height` | `button.extra_large.height` | `k.metrics.button` (chevron in `k.metrics.select`) |

> **Custom icon sets:** Built-in glyphs have ~2–4 units of optical padding on a 16-unit viewBox. If your theme uses edge-to-edge icons, reduce `ButtonMetrics::icon` and `IconButtonMetrics::icon` to ~60% of the button height (e.g. `10 / 12 / 14 / 16 / 20`).

### All `k.metrics` fields (`Metrics`)

Every public field on `Kit::metrics` is `Option<T>` (`None` uses the built-in default, which follows `k.radius`, `k.ty`, and `k.c` live; `Metrics` also stores private flags configured through `Kit::with_*` / `Kit::increased_contrast`). Always spread `..StructName::kit(&k)` so you only specify the fields you want to change.

| Field | Type | Built-in default (`None`) |
|---|---|---|
| `button` | `BySize<ButtonMetrics>` | `ButtonMetrics::kit(&k)` (`16 / 20 / 24 / 28 / 36` pt tall) |
| `icon_button` | `BySize<IconButtonMetrics>` | `IconButtonMetrics::kit(&k)` (`16 / 20 / 24 / 28 / 36` pt square) |
| `icon_button_look` | `IconButtonLook` | `IconButtonLook::kit(&k)` (all `None`; variant defaults for active toggles) |
| `switch` | `BySize<SwitchMetrics>` | `SwitchMetrics::NS_SWITCH` (compact `Switch` only) |
| `switch_look` | `SwitchLook` | `SwitchLook::kit(&k)` (`sheen: true, knob_depth: true, track_border: 0.0`; preset `SwitchLook::flat(&k)`) |
| `standard_switch` | `StandardSwitchMetrics` | `28 × 16` track, `14` thumb, `1` inset (`Switch::standard()`) |
| `field` | `FieldMetrics` | `height: 28.0, large_height: 32.0, padding_x: 8.0, radius: md, focus_width: 1.0, focus_offset: -1.0` |
| `text_area` | `TextAreaMetrics` | `style: ui @ 17.5 lh, padding: 8.0` |
| `text_area_min_height` | `f32` | `80.0` (non-auto-growing `TextArea`) |
| `focus_ring` | `FocusRingMetrics` | `width: 2.0, offset: 2.0` (preset `FocusRingMetrics::inset(w)`; controls with inset defaults keep them when `None`) |
| `checkbox` | `CheckboxColors` | `size: 16.0, radius: sm, border_width: 1.0`, checked `surface_weak` / `std_border` / `std_icon`, unchecked transparent / `border_weak` |
| `checkbox_metrics` | `CheckboxMetrics` | `gap: 12.0, text_gap: 0.0, label_line_height: 24.0, description_line_height: 15.6` |
| `radio_look` | `RadioLook` | `size: 16.0, dot_size: 6.0, sheen: true, dot_depth: true, border_width: 0.5` (preset `RadioLook::flat(&k)`) |
| `segmented` | `SegmentedMetrics` | `height: 28.0, padding_x: 12.0, radius: md, inset: 0.0, gap: 0.0` |
| `segmented_look` | `SegmentedLook` | `SegmentedLook::kit(&k)` (presets `SegmentedLook::flat(&k)`, `SegmentedLook::recessed(&k)`) |
| `disclosure_header_height` | `f32` | `32.0` (`Collapsible`, `Accordion`) |
| `progress` | `ProgressMetrics` | `height: 8.0, border_width: 1.0, track_radius: 999.0, fill_radius: 999.0` |
| `divider_thickness` | `f32` | `1.0` |
| `keybind` | `KeybindMetrics` | `height: 14.0, padding_x: 4.0, radius: xs, border_width: 0.0` |
| `badge` | `BadgeMetrics` | `height: 16.0, padding_x: 4.0, radius: xs, border_width: 0.5` |
| `callout` | `CalloutMetrics` | `padding_x: 12.0, padding_y: 10.0, gap: 10.0, radius: md, border_width: 1.0` |
| `image_zoom` | `ImageZoomMetrics` | `bar_radius: lg, stage_bar_border_width: 0.5` |
| `accordion` | `AccordionMetrics` | `radius: lg, border_width: 1.0, header_padding: 12×8, gap: 0.0, chevron: false` |
| `tab_strip` | `TabStripMetrics` | `radius: md` |
| `dialog` | `DialogMetrics` | `radius: md, padding: 16.0, border_width: 0.0`, default `layer_01` fill, compact 20×20 close button |
| `popup_row` | `PopupRowMetrics` | `height: 28.0, radius: sm, selected_fill: None` (`Menu`, `Select`, `PopupList` rows) |
| `select` | `SelectMetrics` | `chevron: 16.0, chevron_box: 20.0` |
| `popover` | `PopoverMetrics` | `min_width: 200.0, max_width: 320.0, border_width: 1.0` |
| `popover_arrow_inset` | `f32` | `0.0` |
| `menu` | `MenuMetrics` | Compact `padding: 2.0` / `sep: 2.0` / `border_width: 0.0`; standard `4.0` / `4.0` / `1.0`; `check_placement: Trailing` |
| `popup_backdrop` | `PopupBackdrop` | `PopupBackdrop::NONE` (presets `PopupBackdrop::frosted(sigma, alpha)`, `PopupBackdrop::tinted(sigma, fill)`) |

### Recipe: making a form uniformly 32 pt tall

Because control metrics are grouped by component family, moving a form from Rune's compact macOS-like defaults (24 pt buttons, 28 pt fields) to 32 pt controls touches up to five places:

1. `k.metrics.button` — set `regular.height = 32.0` (scales `Button` and any `Select::control_size(ControlSize::Regular)`).
2. `k.metrics.icon_button` — set `regular.size = 32.0`.
3. `k.metrics.field` — set `height = 32.0` (scales `TextInput`, `NumberField`, `DateField`, `TimeField`, `DateTimeField`, and multi-select `Combobox`).
4. `Select` — pass `.appearance(SelectAppearance::Field).control_size(ControlSize::Regular)` so the trigger uses `k.metrics.button.regular.height` (`32.0`) instead of its un-sized `28.0` default.
5. Optional siblings: `k.metrics.segmented` (`height: 32.0`), `k.metrics.popup_row` (`height: 32.0`), and `k.metrics.switch` (remember `Switch::new` defaults to `ControlSize::Mini`).

**Controls that do not follow a 32 pt `k.metrics` target:**
- **Single-value `Combobox`** renders an unsized `SelectAppearance::Field` trigger fixed at `28.0` pt (scaled by `k.text_scale()`) and has no `.control_size(...)` builder; use `.trigger(...)` with a custom trigger element if it must match 32 pt. (Multi-select `Combobox` reads `k.metrics.field.height`.)
- **`Slider` / `RangeSlider`** use fixed heights per `ControlSize` (`16 / 20 / 24 / 28 / 36` pt) with no `k.metrics` override.

### Kit-level and per-widget layout switches

Several layout behaviours live on `Kit` builders or on the widget builder rather than in `k.metrics`:

**Kit-level switches:**

- **`k.with_fill_fields(true)`:** makes the four 280 pt-default form controls — `TextInput`, `TextArea`, `Select` (`SelectAppearance::Field`), and `Combobox` — fill their parent width when no explicit `.width(...)` is set. Explicit `.width(...)` still wins, while `SelectAppearance::Inline` and compact typed fields (`NumberField` 160 pt, `DateField` 164 pt, `TimeField` 140 pt, `DateTimeField` 260 pt) keep their own defaults.
- **`k.with_touch_controls(true)`:** enforces a `44.0` pt minimum hit-target floor on buttons, icon buttons, fields, popup rows, selects, and inline field action buttons. Propagated automatically from `KitEnv::touch_controls` when using `KitTheme::new`.
- **`k.with_text_scale(scale)`:** scales `Type` and text-bearing control metrics (clamped to `0.5..=3.0`, opt-in). Configure `k.metrics` overrides **before** calling `with_text_scale` so your custom metrics scale with the rest.
- **`k.with_hour_cycle(cycle)`:** default 12/24-hour clock cycle for `TimeField`, `DateTimeField`, and `TimeWheel`.
- **`k.increased_contrast()`:** moves muted/faint text & icons 50% toward base ink, borders 33% toward `text_base`, raises `legible_text()` floors to `7.0:1` (body) / `4.5:1` (faint), and holds `field_placeholder_color()` to `7.0:1`.
- **Kit flags:** `k.invalid_text` (paint invalid input text/placeholder/caret in `danger.fg`, default `false` on `neutral`, `true` on `opencode`), `k.segments_fit_labels` (let fixed-width `SegmentedControl` size to labels when equal shares would truncate), `k.popover_escape` (close `Popover` on Escape from anywhere), `k.forced` (`Option<Color>` for forced-colors mode).

**Per-widget switches that are easy to miss:**

- **`Select`:** defaults to borderless `SelectAppearance::Inline`. Use `.appearance(SelectAppearance::Field)` for a boxed form select, `.fill()` (or `k.with_fill_fields(true)`) for full width, and `.control_size(...)` to link its height to `k.metrics.button`.
- **`Slider` / `RangeSlider`:** default width is `180.0` pt; call `.fill()` for full parent width or `.width(w)` for a fixed width, and `.control_size(...)` to pick the track/knob tier.
- **`Switch`:** defaults to `ControlSize::Mini` with sheen & knob depth; use `.control_size(...)`, `.flat()` (or `SwitchLook::flat`), `.standard()`, `.web()`, or `.track_on_color(color)`.
- **`TextInput`:** default width is `280.0` pt unless `k.with_fill_fields(true)` or `.width(None)`; `.large()` uses `FieldMetrics::large_height`; `.plain()` strips the box chrome for toolbars/headers.
- **`TextArea`:** submits on Return by default (for chat composers); document editors should pass `.return_inserts_newline(true)`.
- **`Field` + `TextInput`:** `TextInput::label` and `description` are accessibility-only (not drawn). Wrap inputs in `Field::new().label(...).prefix(...).suffix(...).error_opt(...).control(...)` for visible labels and help text, while still passing `.label(...)` on the inner input for screen readers.

## 5. App-facing defaults worth knowing

- **`Dialog` height and body padding:** `Dialog::new(key, title)` defaults to a fixed **`480 × 368` pt** panel with **`body_padded: false`** (edge-to-edge body). For a content-sized form dialog with header-aligned margins, chain `.fit().body_padded(true)` (and `.body_scrollable(true)` if content may exceed the viewport, or `.width(w)` / `.height(h)` for explicit sizing).
- **`Button::shortcut` is a visual/a11y hint only:** `Button::shortcut("cmd+s")` and `IconButton::shortcut(...)` format and append the shortcut to the tooltip (`El::help`) and expose it to assistive technology, but do **not** register a key handler. Bind window-wide shortcuts with `App::on_key_capture` (before focused controls see keys) or scoped shortcuts with `El::on_key`.
- **`Chrome::DEFAULT` on macOS and `cx.titlebar_inset()`:** `Chrome::DEFAULT` enables `full_size_content: true`, so on macOS the view extends under the transparent titlebar and the traffic-light buttons overlap the top-leading corner (`~70` pt wide at the default origin). Add `cx.titlebar_inset()` as leading padding on your top bar (it returns `0.0` on platforms or chrome modes without overlaid traffic lights), use `rune_kit::shell::{Page, Toolbar, WindowTitlebar}`, or switch to a standard titled window with `Chrome { full_size_content: false, ..Chrome::DEFAULT }`.
- **Macro-generated builders and `docs/kit-api-index.md`:** `docs/kit-api-index.md` scans explicit `pub` declarations without expanding crate-local macros, so macro-generated methods — such as `TextInput::{placeholder, on_edit, width, leading_icon}`, `Select::{current, on_toggle, control_size, fill}`, `Button::{control_size, shortcut, on_press}`, and `Slider::{fill, control_size}` — are omitted from the index. Check rustdoc (`cargo doc --no-deps -p rune-kit-core`) or the component source when looking up builder methods.
