import { useEffect, useRef } from "react";
import type { CSSProperties } from "react";
import init, { mount_rune_island } from "./pkg/app.js";
import type { JsIslandHandle } from "./pkg/app.js";

let wasmReady: Promise<unknown> | null = null;
function ensureRuneReady() {
  wasmReady ??= init().catch((err) => {
    wasmReady = null;
    throw err;
  });
  return wasmReady;
}

export interface RuneIslandProps<TDetail = unknown> {
  name: string;
  props?: Record<string, unknown>;
  event?: string;
  onEvent?: (detail: TDetail, event: CustomEvent<TDetail>) => void;
  className?: string;
  style?: CSSProperties;
}

// Mounts a registered Rune island inside a container `<div>` (safe under React `<StrictMode>`
// because each mount receives a fresh Rune-owned `<canvas>` removed on cleanup).
export function RuneIsland<TDetail = unknown>({
  name,
  props,
  event,
  onEvent,
  className,
  style,
}: RuneIslandProps<TDetail>) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const handleRef = useRef<JsIslandHandle | null>(null);
  const propsJson = JSON.stringify(props ?? {});
  const propsJsonRef = useRef(propsJson);
  const onEventRef = useRef(onEvent);
  propsJsonRef.current = propsJson;
  onEventRef.current = onEvent;

  useEffect(() => {
    const el = hostRef.current;
    if (!el || !event) return;
    const listener = (ev: Event) => {
      const custom = ev as CustomEvent<TDetail>;
      onEventRef.current?.(custom.detail, custom);
    };
    el.addEventListener(event, listener);
    return () => el.removeEventListener(event, listener);
  }, [event]);

  useEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    let cancelled = false;
    void ensureRuneReady()
      .then(() => {
        if (cancelled) return;
        handleRef.current = mount_rune_island(el, name, propsJsonRef.current);
      })
      .catch((err) => {
        if (!cancelled) console.error(err);
      });
    return () => {
      cancelled = true;
      handleRef.current?.unmount();
      handleRef.current = null;
    };
  }, [name]);

  useEffect(() => {
    handleRef.current?.update(propsJson);
  }, [propsJson]);

  return <div ref={hostRef} className={className} style={style} />;
}
