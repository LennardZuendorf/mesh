---
type: entrypoint
scope: design
name: Mesh
description: Cyberpunk identity for a precise local synchronization utility.
design_format: google-labs-code/design.md-compatible
children: []
updated: 2027-01-01
colors:
  primary: "#35E7FF"
  secondary: "#F36BFF"
  neutral: "#080B12"
  surface: "#111827"
  surface-raised: "#1A2435"
  border: "#64748B"
  divider: "#263345"
  on-surface: "#EDF5FF"
  muted: "#9AAEC8"
  on-primary: "#080B12"
  success: "#62E5AE"
  warning: "#FFD166"
  danger: "#FF718E"
  paused: "#A5AFC2"
typography:
  title:
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace"
    fontSize: 22px
    fontWeight: 600
    lineHeight: 1.25
  body:
    fontFamily: "-apple-system, BlinkMacSystemFont, sans-serif"
    fontSize: 13px
    fontWeight: 400
    lineHeight: 1.5
  label:
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace"
    fontSize: 12px
    fontWeight: 600
    lineHeight: 1.4
    letterSpacing: 0.04em
  data:
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace"
    fontSize: 12px
    fontWeight: 400
    lineHeight: 1.5
rounded:
  none: 0px
  sm: 4px
  md: 8px
spacing:
  xs: 4px
  sm: 8px
  md: 12px
  lg: 16px
  xl: 24px
  xxl: 32px
components:
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.on-primary}"
    typography: "{typography.body}"
    rounded: "{rounded.sm}"
    padding: "{spacing.sm}"
    height: 32px
  button-secondary:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.on-surface}"
    typography: "{typography.body}"
    rounded: "{rounded.sm}"
    padding: "{spacing.sm}"
    height: 32px
  status-badge:
    backgroundColor: "{colors.surface-raised}"
    textColor: "{colors.muted}"
    typography: "{typography.label}"
    rounded: "{rounded.sm}"
    padding: "{spacing.xs}"
  panel:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.on-surface}"
    rounded: "{rounded.md}"
    padding: "{spacing.lg}"
---

# Mesh — Design

**Product:** [product.md](product.md). **Architecture:** [tech.md](tech.md). **Delivery:** [plan.md](plan.md).

## Overview

Mesh uses a cyberpunk visual language: graphite surfaces, restrained electric accents, angular geometry and circuit-inspired identity. It remains a readable operational tool. Verified state, errors and the next available action take priority over decoration. The installed Rust CLI and the macOS status preview are separate surfaces.

The interface tokens above govern the status clients. Verify them in the rendered desktop during implementation. The app icon uses the separate brand colors below.

### Identity

The [Mesh app icon](../../crates/meshed-menu-bar/ui/icon.svg) shares Proxy’s macOS icon system. It uses a blue three-node glyph (`#5B8DEF`) with a hard shadow (`#2F55A8`) on an ink tile (`#0A0A0C`) with a subtle rim (`#3A3A42`) and corner dot. Keep the tile and glyph recognizable at small sizes. Keep the bundle artwork unchanged. The [panel tile](../assets/icon.svg) shares the README artwork with white nodes, a gray offset shadow and a blue corner square.

Use the [normal template](../../crates/meshed-menu-bar/icons/mesh.svg) and [attention template](../../crates/meshed-menu-bar/icons/mesh-attention.svg) at 22 points in the macOS menu bar. macOS tints both templates. Keep every pixel of the normal symbol in place and add only the lower-right exclamation mark and an accessible status label for attention. Keep the wordmark out of small icons.

## Colors

Use `neutral` for the canvas, `surface` for contained content and `surface-raised` for raised panels. `on-surface` and `muted` are readable foregrounds; `divider` is decorative separation only. Identifying control boundaries use `border`, not the low-contrast divider token.

Use cyan `primary` for primary actions, focus and activity. Use magenta `secondary` sparingly for brand details or selection accents. Neither accent establishes successful synchronization. A cyan-filled control uses `on-primary` text; do not put white text on a bright neon fill.

| Daemon state | Color role | Required additional cue |
|---|---|---|
| Synchronized | success | Confirmation icon and explicit label |
| Running | primary | Activity icon and explicit label |
| Pending | muted | Pending icon and explicit label |
| Partial | warning | Incomplete-delivery icon and explicit label |
| Blocked | danger | Attention icon and explicit label |
| Paused | paused | Pause icon and explicit label |
| Unavailable | muted | Disconnected icon and explicit label |

Conflicts to review and files that are not backed up are separate notices beside the state. Use the warning role with an icon, a count and a label. Unresolved conflicts block synchronization. Previously resolved conflicts can remain available for review.

Clients render the daemon's authoritative state. Cached success, a skip or an attractive green accent cannot override unavailable or incomplete verification. Apply foreground roles on opaque surfaces; any new fill/foreground pair needs its own contrast check.

The menu bar icon signals when a repository needs attention. Its menu names the affected repository and destination and shows the last verified time when known. The terminal UI supports keyboard selection of a repository to inspect its phase, destination outcomes and failure reason. Use the same state labels on both surfaces. A disconnected view labels prior observations as stale. Keep those labels legible with terminal colors disabled and with a monochrome menu bar icon.

## Typography

Use the title role for short headings, label for compact section labels and data for refs, SHAs, timestamps and aligned numbers. Use the system body role for explanations, controls and errors. Reserve uppercase for short section labels; keep repository names, refs and messages in their original case. Use tabular figures for changing numeric values. Do not shrink operational text below the data/body roles or use ornamental display lettering for long messages. The logo wordmark is artwork, not the body font.

## Layout

The macOS accessories share a 416 pt preferred width. Fit the height to the content and the active display. Keep the header and footer visible while the grouped body scrolls. On unusually short screens every control must remain reachable. Use 12 px horizontal insets, 8 px between cards, a 17 px title, 13 px body, 12 px secondary text and controls at least 32 px high.

Use the shadcn/ui Base UI preset (base-nova) for shared buttons and accordions. Use a 22 pt monochrome menu bar template and a 34 px header tile. Compare the painted edges and weight of the normal templates at 1× and 2×. Place source and freshness beneath the title and the outcome at the right. Reserve green for current success. Keep focus, scroll position and expanded rows stable during refresh. Escape dismisses the panel and returns keyboard focus to the menu bar. Quitting exits only the accessory.

Use **mesh** and **Quit mesh** in the status panel. Keep the installed bundle named `Mesh.app`. A scheduled result always says **Last report**. For attention, add a small exclamation mark to the lower right. Keep the three nodes and connecting strokes pixel-identical in both states.

Use the spacing scale consistently. Prefer compact aligned rows, clear grouping and one obvious primary action per section. Keep controls at least 32px high in the custom UI and allow rows/content to grow when text wraps. Long paths and errors must remain inspectable; decoration cannot consume their space. Scope screen layouts and navigation to the linked feature design.

## Elevation & Depth

Use opaque tonal layers and one-pixel borders. Reserve subtle edge glow for a focused or selected accent, never for body text. Avoid full-surface bloom, translucent text backdrops and ornamental layers that reduce readability. Keyboard focus uses a visible solid outline with separation from the control; glow is supplementary.

## Shapes

Use small radii for controls and restrained clipped-corner accents for branding or panel framing. Keep hit regions rectangular and predictable. Keep real macOS menus, dialogs and window controls recognizable. The custom window defaults to the dark palette; system-owned chrome and template menu bar icons follow macOS appearance.

## Components

| Pattern | Use when | Rule |
|---|---|---|
| Primary/secondary buttons | A section offers an action | Use the canonical foreground/fill pairing and clear labels |
| Status badge | A verified operational state is shown | Pair the semantic color with text and an icon |
| Panel or data row | Related facts need grouping | Use tonal hierarchy and aligned labels before ornament |
| Monospace identifier | Exact technical identity matters | Preserve case and provide access to the complete value |
| Attention message | Work is blocked or incomplete | State the cause and available action in plain language |

The theme never changes authorization, status precedence, preview/apply semantics or the distinction between quitting the UI and pausing synchronization.

## Do's and Don'ts

- Keep neon accents sparse, shapes deliberate and operational copy plain. Use actual state labels rather than fictional terminal jargon.
- Meet [text contrast of at least 4.5:1](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html) for ordinary UI text and [3:1 for identifying controls, focus indicators and meaningful graphics](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html). Check actual foreground/background combinations, not isolated swatches.
- Preserve keyboard operation, visible focus, readable errors and accessible names. Never encode a state or action with color alone.
- Use only brief purposeful transitions. Respect reduced motion by removing nonessential animation; avoid continuous pulses, scan lines, glitch effects, flicker, fake terminal streams and animated backgrounds.
- Keep the base brand mark legible in monochrome and both menu bar appearances. Native tray status may use monochrome variants, badges or adjacent labels; never require neon color to distinguish states.
- Keep all runtime presentation assets local. Do not add remote font loads or a styling dependency merely to express this identity.

## Status surfaces

Use **Mesh** for the product and **Data Mesh** for the folders, repositories, versions and access a person manages. Use **backup** for saving and recovering copies. Name the local tool interface **File MCP** and the remote gateway **File Bridge**. Show access as a separate permission from storage.

Offer **Enable sync** for every folder. Show where Mesh keeps its Git metadata, the exact destinations and branches, who can read or change files and which permissions remain unknown. Explain that committed edits and deletions from another clone can reach this folder and the other destinations. Show exclusions and incoming changes before confirmation. Use file names and versions in the summary, with branch and commit details available on request. Require a new preview for existing backups before applying incoming changes.

The terminal and macOS clients read one daemon snapshot. Distinguish **Saved locally**, **Waiting for changes**, **Needs review** and **Verified** at a named location. Show pending edits, incoming work, the last verified version at each destination, remote access and held files separately. Explain stale evidence and failures in text. The first view fits the most important state and last verified time, with details one action away.

The CLI shows both versions and the common base of each conflict. The user can edit a proposed result, inspect its diff, confirm it and resume sync. Show what remains unresolved after a restart. For a pending incoming deletion, show the affected paths and the source of the change. The CLI can approve or decline it independently of any conflict. Neither the menu nor the TUI can authorize deletions or finalize a merge.

The Rust TUI follows the user's terminal palette and keeps every state readable with colors disabled. The menu bar uses a simplified template icon, an accessible status name and compact native labels. Closing either client leaves the service running.

### GitHub setup wizard

Begin with a local trial. Show the selected source, its current writer, required access and the exact host before asking for credentials. On macOS explain the folder permission and bundled Git. Separate initialization, access review, service preview and activation. Existing container profiles keep their current route until the operator explicitly reconnects them.

Offer **GitHub App**, **Dedicated GitHub CLI** and **Dedicated SSH key**. Explain the bot option and the identity that will appear on GitHub. Show the owner, repository access, setup permissions, ongoing permissions, affected sources and exact destination before confirmation. Separate identity authorization from enabling sync. Make cancel, retry and reconnect available without losing a saved version. Never display a secret in status or diagnostics.

Label **Saved locally**, **Waiting for access** and **Verified** independently. Name the affected location and the next action. Present a local Mesh commit label separately from the account or app that sent it. Preserve an accessible keyboard path and equivalent noninteractive review using non-secret references.

### Diagnostics for people and agents

Provide passive inventory and machine-readable health checks. Report installed and running versions separately, the active writer, sandbox and Git availability, source permission, identity method, last attempt and last verified time per destination. Separate stale evidence from its underlying cause. A lock skip shows no attempt and keeps historical verification. An accepted push without branch readback remains unverified.

Use stable reason codes, a safe next action and a distinct unhealthy exit status. Distinguish lost folder access, missing helpers, revoked grants, signing errors, provider policy rejection and branch mismatch. Keep output free of tokens and private paths. Inspection must never start a writer, borrow administrator access or trigger login.

## Feature Design Index

| Feature | Design detail |
|---|---|
| Read-only status clients | Tauri menu bar summary and terminal repository detail follow the shared status rules above |
| Configuration and recovery | The CLI owns these. Desktop controls are outside the current [delivery sequence](plan.md#feature-sequence). |

This flat root follows the token-plus-prose [DESIGN.md format](https://github.com/google-labs-code/design.md). Feature flows stay in the existing Superpowers artifacts; this identity update does not create a fallback feature folder.
