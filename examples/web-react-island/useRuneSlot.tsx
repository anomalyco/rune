import { useEffect, useState } from "react";
import type { ReactNode, ReactPortal } from "react";
import { createPortal } from "react-dom";

interface RuneSlotEventDetail {
  name: string;
}

interface RuneGlobal {
  slot?: (name: string) => HTMLElement | null;
}

function readRuneSlot(name: string): HTMLElement | null {
  const rune = (globalThis as typeof globalThis & { rune?: RuneGlobal }).rune;
  return rune?.slot?.(name) ?? null;
}

// Tracks the mounted DOM container `<div>` for a Rust `NativeView::named(name)` slot without
// app-specific `wasm_bindgen` exports. Pass `root` (such as an island host element or `<canvas>`)
// to scope event listeners; defaults to `document`.
export function useRuneSlot(name: string, root?: EventTarget | null): HTMLElement | null {
  const [container, setContainer] = useState<HTMLElement | null>(() => readRuneSlot(name));

  useEffect(() => {
    const target = root ?? (typeof document !== "undefined" ? document : null);
    setContainer(readRuneSlot(name));
    if (!target) return;

    const onMount = (ev: Event) => {
      const detail = (ev as CustomEvent<RuneSlotEventDetail>).detail;
      if (detail?.name === name) setContainer(readRuneSlot(name));
    };
    const onUnmount = (ev: Event) => {
      const detail = (ev as CustomEvent<RuneSlotEventDetail>).detail;
      if (detail?.name === name) setContainer(readRuneSlot(name));
    };

    target.addEventListener("runeslotmount", onMount);
    target.addEventListener("runeslotunmount", onUnmount);
    return () => {
      target.removeEventListener("runeslotmount", onMount);
      target.removeEventListener("runeslotunmount", onUnmount);
    };
  }, [name, root]);

  return container;
}

export interface RuneSlotProps {
  name: string;
  root?: EventTarget | null;
  children: ReactNode;
}

// Portals `children` into the named Rune `NativeView` slot while it is mounted.
export function RuneSlot({ name, root, children }: RuneSlotProps): ReactPortal | null {
  const container = useRuneSlot(name, root);
  return container ? createPortal(children, container) : null;
}
