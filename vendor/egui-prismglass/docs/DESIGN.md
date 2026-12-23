# The Prism design system

This is the reasoning behind `egui-prismglass`: what each token is for, when to use which
component, and the rules that keep a screen calm. The [API docs](https://docs.rs/egui-prismglass)
say how to call things; this page says when.

- [Principles](#principles)
- [Choosing a material](#choosing-a-material)
- [Spectrum: color as a signal](#spectrum-color-as-a-signal)
- [Tokens](#tokens)
- [Choosing a component](#choosing-a-component)
- [Accessibility](#accessibility)
- [Building your own widget](#building-your-own-widget)

## Principles

1. **Content is solid, glass floats.** Glass says "this layer is above the others". If everything
   is glass, nothing is above anything.
2. **One accent, used once.** One primary button per view. Everything else is neutral.
3. **Hairlines before shadows, spacing before hairlines.** Separate with space first, then a 1 pt
   line. Shadows are only for layers that really float.
4. **Color never works alone.** Every status has a word or an icon next to its color.
5. **Numbers do not jump.** Values that change are set in tabular figures.
6. **Motion explains, then stops.** Transitions take 100 to 240 ms. Nothing loops unless it is
   reporting something live.

## Choosing a material

`SurfaceStyle` decides what containers are made of. All components work in all of them.

| Material | Presets | What it looks like | Use it for |
| :--- | :--- | :--- | :--- |
| `Layered` (default) | `prism_dark`, `prism_light` | Solid content; frosted glass for sidebars, menus and dialogs | Productivity apps, tools, dashboards |
| `Frosted` | `prism_glass_dark`, `prism_glass_light` | Every container is glass over a backdrop | Launchers, media apps, showpieces |
| `Spectrum` | `spectrum_dark`, `spectrum_light` | Opaque ink on pure black or white; color only as a signal | Live, broadcast, audio and monitoring tools |
| `Glass`, `Minimal` | `frost`, `onyx`, `glacial`, `minimal_*` | The classic v0.2 looks | Existing apps |

Switching is one line, and it can happen at run time:

```rust,ignore
ctx.set_prism_theme(PrismTheme::spectrum_dark());
```

## Spectrum: color as a signal

Spectrum is the language designed for PrismCast, a live streaming studio. On a screen that someone
watches for hours, a colored button and a red "you are live" light compete for the same attention.
So Spectrum takes color away from decoration and gives it all to status.

- **The canvas is absolute.** `#000000` or `#FFFFFF`. No tinted grays, no gradients, no backdrop.
- **The accent is the text color.** A primary button is white on black, or black on white.
- **Depth is ink, not shadow.** Four steps (canvas, surface, raised, control) and two hairlines.
- **Six colors, each with one meaning** (`PrismTheme::spectrum`):

  | Color | Meaning |
  | :--- | :--- |
  | Red | Live, recording, clipping, destructive |
  | Orange | Close to the limit |
  | Yellow | Attention, standby, reconnecting |
  | Green | Healthy, connected, done |
  | Blue | Information |
  | Violet | The end of the spectrum; never used alone |

- **The whole spectrum means one thing: on air.** `SpectrumButton` for the action that starts it,
  `LiveBeam` under the title bar while it lasts. Never use both at once, and never as decoration.
- **Geist for words, Geist Mono for measurements.** Turn on the `geist` feature to bundle them.
  Without it, Spectrum is set in Inter.

`LivePill`, `LiveBeam` and `SpectrumButton` also work in the other materials.

### Differences from PrismCast

The library follows PrismCast v5 with these deliberate changes, all for contrast:

- Muted text is one step stronger (`#7E7E84` dark, `#6A6A70` light), so captions reach 4.5:1.
- On light, success, warning and danger are darker than the pure spectrum colors when they are used
  as text. Fills, meters and the beam keep the original colors.

## Tokens

Widgets never hardcode a color, a radius or a duration. They read `PrismTheme::from_ctx(ctx)`.

### Color

| Token | Use |
| :--- | :--- |
| `palette.canvas` | The window behind everything |
| `palette.text_primary` / `text_secondary` / `text_muted` | Titles and values / labels and body / captions and placeholders |
| `palette.accent` | The primary action, selection, focus |
| `palette.success` / `warning` / `danger` | Status |
| `neutrals.surface` / `raised` / `sunken` | Content / controls on it / rails and tracks in it |
| `neutrals.border` / `border_strong` | Between regions / around controls |
| `neutrals.hover` / `selected` | Row states, layered over any surface |

`readable_ink(background)` picks black or white text for a color you only know at run time, and
`contrast_ratio(a, b)` lets you test your own palette.

### Radius

`sm` 8 for inputs, `md` 10 for buttons, `lg` 14 for cards, `xl` 18 for dialogs, `pill` for status.
A shape inside another uses a smaller radius than the one around it.

### Density

| `Density` | Control | For |
| :--- | :---: | :--- |
| `Compact` | 28 pt | Editors, DAWs, monitoring walls |
| `Comfortable` (default) | 32 pt | Desktop apps |
| `Spacious` | 40 pt | Touch screens, kiosks |

```rust,ignore
let theme = PrismTheme::prism_light().with_density(Density::Compact);
```

Sizes you set yourself (`GlassButton::min_size`, `GlassListRow::height`) are not scaled.

### Motion

| Token | Duration | For |
| :--- | :---: | :--- |
| `motion.fast` | 100 ms | Hover, press, dismissal |
| `motion.base` | 160 ms | Menus, dialogs, moving a selection |
| `motion.slow` | 240 ms | Disclosure groups |

`PrismTheme::with_reduced_motion(true)` makes every transition jump to its end and stops pulses,
shimmers and the spectrum. egui does not report the system setting, so connect it to your own
preference.

### Type

| Function | For |
| :--- | :--- |
| `prism_font(ctx, size, weight)` | Text: 13 for controls, 12 for captions, 15 or more for titles |
| `prism_numeric_font(...)` | Values that change: tabular figures, or Geist Mono in Spectrum |
| `prism_mono_font(...)` | Codes, keys, paths |

There are three weights: Regular for reading, Medium for controls and names, Semibold for titles.

## Choosing a component

**Pick one of several**

| Situation | Component |
| :--- | :--- |
| Different content on the same page | `GlassTabs` |
| 2 to 4 short options or filters | `GlassSegmented` |
| 5 or more options, or little space | `GlassSelect` |
| Options that need a sentence each | `GlassChoiceCard` |
| Places in the app | `GlassSidebar` with `SidebarItem` |

**Enter a number**

| Situation | Component |
| :--- | :--- |
| The feel matters more than the value | `GlassSlider` |
| The value matters: position, opacity, bitrate | `GlassNumberField` |
| Gain on a mixer | `GlassFader`, next to a `GlassMeter` |

**Tell the user something**

| Situation | Component |
| :--- | :--- |
| What a control does | `GlassTooltip` |
| It happened, and nothing is needed | `GlassToasts` |
| It is still true, and it affects this area | `GlassBanner` |
| It cannot be undone; decide now | `GlassModal` |
| The state of one item | `GlassBadge` |
| There is nothing here yet | `GlassEmptyState`, with the action that fixes it |

**Run a command**

| Situation | Component |
| :--- | :--- |
| The main action of the view | `GlassButton::primary`, once |
| Other actions | `secondary`, then `ghost` |
| It destroys something | `danger`, only in the dialog that confirms it |
| Many actions on one item | `GlassMenu` |
| Every action in the app, from the keyboard | `CommandPalette` |

**Show data**: `GlassTable` for rows with columns (it lays out only visible rows), `GlassListRow`
for rows with one name, `GlassGroup` for settings.

## Accessibility

What the library guarantees, and tests:

- Primary, secondary and muted text, status text and labels on the accent have at least 4.5:1
  contrast in every Prism and Spectrum preset (`tests/behavior.rs`).
- Every component has a role and a name for screen readers through AccessKit.
- Every component works from the keyboard. Tabs, segments and tables use the arrow keys; the
  focus ring appears for keyboard users and stays hidden for mouse users.

What stays with you:

- Give icon-only buttons a `GlassTooltip`, so sighted users get the name too.
- Label a control that has no visible text: `GlassSelect::accessible_label`, `GlassMeter::label`,
  `GlassFader::label`. `GlassGroup` rows do this for you.
- A custom accent or tint is your color, so check it with `contrast_ratio`.

## Building your own widget

```rust
use egui_prismglass::{
    FontWeight, PrismTheme, paint_focus_ring, prism_font,
};

fn tag(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let theme = PrismTheme::from_ctx(ui.ctx());
    let font = prism_font(ui.ctx(), 12.0, FontWeight::Medium);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, theme.palette.text_secondary);

    let size = egui::vec2(galley.size().x + 16.0, theme.density.height(24.0));
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text)
    });

    let fill = if response.hovered() { theme.neutrals.hover } else { theme.neutrals.raised };
    ui.painter().rect_filled(rect, theme.radius.sm, fill);
    let pos = rect.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, theme.palette.text_secondary);
    paint_focus_ring(ui, &response, rect, theme.radius.sm);
    response
}
```

Before calling it done, look at it in all six Prism and Spectrum presets, in the three densities,
disabled, and with only the keyboard. The demo's **Components** page switches between all of these.
