- **The OpenCode theme's light focus ring is `blue-600` (#3b5cf6), one step darker than its
  `border-border-focus` (`blue-500`, #7698fd).** The old ring was 2.73:1 on the page and 2.62:1 on
  layer 01, under the 3:1 a focus indicator needs (WCAG 1.4.11); the new one is 5.19:1 and 4.97:1
  (4.47:1 on layer 03). `Kit::c.border_focus` changes in light only, so goldens with a focus ring
  in light move; dark is unchanged (#a2bcff, 9.63:1). `theme.json` stays as `@opencode/ui`
  resolves it.
