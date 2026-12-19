import { useState } from "react";
import { RuneIsland } from "./RuneIsland";

interface CounterChange {
  count: number;
  delta: number;
  label: string;
}

export function App() {
  const [counts, setCounts] = useState({ primary: 1, secondary: 10 });
  const [showSecondary, setShowSecondary] = useState(true);

  return (
    <main style={{ display: "grid", gap: 16, maxWidth: 360 }}>
      <RuneIsland<CounterChange>
        name="counter"
        props={{ label: "Primary", count: counts.primary }}
        event="rune-counter-change"
        onEvent={(detail) => setCounts((prev) => ({ ...prev, primary: detail.count }))}
        style={{ width: "100%", height: 120 }}
      />
      <button type="button" onClick={() => setShowSecondary((open) => !open)}>
        {showSecondary ? "Unmount secondary" : "Mount secondary"}
      </button>
      {showSecondary && (
        <RuneIsland<CounterChange>
          name="counter"
          props={{ label: "Secondary", count: counts.secondary }}
          event="rune-counter-change"
          onEvent={(detail) => setCounts((prev) => ({ ...prev, secondary: detail.count }))}
          style={{ width: "100%", height: 120 }}
        />
      )}
    </main>
  );
}
