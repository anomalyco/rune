// A panel a Rune app hosts: a header that counts presses, a pulse driven by task.wait, a
// signal, and a 1,000-row virtual list. Edit this file while the app runs: it reloads in place
// and keeps the selection and counters (saveHotState / loadHotState).
const ui = require("@rune/ui");
const rows = require("@self/rows");
const showcase = require("@self/showcase");

const state = {
  selected: -1,
  presses: 0,
  pulse: 0,
  pings: 0,
  shuffles: 0,
  tab: "list",
  pill: 0,
  cardSlot: 0,
  scrollY: 0,
  scrollMaxY: 0,
  scrollFy: 0,
};

const items = rows.items(1000);
let listVersion = 0;
let headerVersion = 0;
let pulsing = null;
const pinged = require("@rune/signal").new();

function changed(list) {
  headerVersion += 1;
  if (list) {
    listVersion += 1;
  }
}

pinged.Connect((n) => {
  state.pings = n;
  changed(false);
});

function select(i) {
  state.selected = i;
  state.presses += 1;
  changed(true);
}

function pulse() {
  if (pulsing) {
    task.cancel(pulsing);
  }
  pulsing = task.spawn(async () => {
    for (let step = 10; step >= 0; step -= 1) {
      state.pulse = step;
      changed(false);
      await task.wait(0.08);
    }
    pulsing = null;
  });
}

function button(key, label, onPress) {
  return ui.row(
    {
      key,
      px: 10,
      py: 4,
      radius: 6,
      fill: "control-off",
      hover: "hover",
      press: "press",
      pressScale: 0.96,
      onPress,
    },
    [ui.text(label, { size: 12, weight: "medium" })],
  );
}

function header() {
  const selected = state.selected >= 0 ? `#${state.selected + 1}` : "none";
  return ui.col({ key: "header", w: "full", px: 16, pt: 14, pb: 10, gap: 8 }, [
    ui.row({ w: "full", gap: 8, align: "center" }, [
      ui.text("PsychoScript panel", { size: 15, weight: "semibold" }),
      ui.spacer(),
      ui.text(
        `${items.length} rows · selected ${selected} · ${state.presses} presses`,
        { size: 12, color: "text-secondary" },
      ),
    ]),
    ui.row({ w: "full", gap: 6, align: "center" }, [
      button("shuffle", "Shuffle", () => {
        state.shuffles += 1;
        rows.shuffle(items, state.shuffles);
        changed(true);
      }),
      button("pulse", "Pulse", pulse),
      button("ping", "Ping", () => {
        pinged.Fire(state.pings + 1);
      }),
      button("tab-toggle", state.tab === "list" ? "Props" : "List", () => {
        state.tab = state.tab === "list" ? "props" : "list";
        changed(false);
      }),
      ui.spacer(),
      ui.box(
        {
          w: 120,
          h: 6,
          radius: 3,
          fill: "separator",
          role: "progressbar",
          label: "Pulse progress",
        },
        [
          ui.box({
            w: `${state.pulse * 10}%`,
            h: "100%",
            radius: 3,
            fill: ui.hex("#009fff"),
          }),
        ],
      ),
      ui.text(`${state.pings} pings`, { size: 12, color: "text-secondary", w: 60 }),
    ]),
  ]);
}

function render(view) {
  let body;
  if (state.tab === "props") {
    body = showcase.render(
      state.pill,
      state.cardSlot,
      view.reducedMotion,
      state.scrollY,
      state.scrollMaxY,
      state.scrollFy,
      (i) => {
        state.pill = i;
        changed(false);
      },
      () => {
        state.cardSlot = 1 - state.cardSlot;
        changed(false);
      },
      (e) => {
        state.scrollY = e.y;
        state.scrollMaxY = e.maxY;
        state.scrollFy = e.fy;
      },
    );
  } else {
    body = ui.virtualList({
      key: "items",
      w: "full",
      grow: 1,
      count: items.length,
      estimatedRowHeight: 28,
      version: listVersion,
      renderRow(i) {
        return rows.row(items[i], i === state.selected, () => {
          select(i);
        });
      },
    });
  }
  return ui.col({ key: "panel", w: "full", h: "full", fill: "bg" }, [
    view.Memo("header", headerVersion, header),
    ui.box({ w: "full", h: 1, fill: "separator" }),
    body,
  ]);
}

module.exports = {
  render,
  // For the host: select a row, switch tabs, and read the selection.
  select,
  setTab(tab) {
    state.tab = tab;
    changed(false);
  },
  selected() {
    return state.selected;
  },
  // A 20-row stateful panel: the rebuild the performance gate measures.
  panel20(_view) {
    return rows.panel20(state.presses);
  },
  saveHotState() {
    return state;
  },
  loadHotState(saved) {
    if (saved && typeof saved === "object") {
      for (const k of Object.keys(saved)) {
        state[k] = saved[k];
      }
    }
    rows.shuffle(items, state.shuffles);
  },
};