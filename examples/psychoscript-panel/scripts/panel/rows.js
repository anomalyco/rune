const ui = require("@rune/ui");

const NAMES = [
  "alpha", "bravo", "charlie", "delta", "echo",
  "foxtrot", "golf", "hotel", "india", "juliet",
];

function items(n) {
  const out = new Array(n);
  for (let i = 0; i < n; i += 1) {
    const id = i + 1;
    out[i] = {
      id,
      name: `${NAMES[i % NAMES.length]} ${id}`,
      size: (id * 7919) % 1000,
      done: id % 3 === 0,
    };
  }
  return out;
}

// Reorders sizes deterministically for round `seed`.
function shuffle(list, seed) {
  for (let i = 0; i < list.length; i += 1) {
    const id = i + 1;
    list[i].size = (id * 7919 + seed * 104729) % 1000;
  }
}

function row(item, selected, onPress) {
  return ui.row(
    {
      key: item.id,
      w: "full",
      h: 28,
      px: 16,
      gap: 10,
      align: "center",
      fill: selected ? "control-off" : null,
      hover: "hover",
      onPress,
    },
    [
      ui.text(`#${item.id}`, { size: 11, mono: true, color: "text-secondary", w: 44 }),
      ui.text(item.name, { size: 13, grow: 1, truncate: true }),
      ui.box({ w: 100, h: 4, radius: 2, fill: "separator" }, [
        ui.box({ w: item.size / 10, h: 4, radius: 2, fill: ui.hex("#009fff") }),
      ]),
      ui.text(item.done ? "done" : "open", {
        size: 11,
        color: item.done ? ui.hex("#30a46c") : "text-secondary",
        w: 36,
      }),
    ],
  );
}

const LABELS = [
  "Session", "Messages", "Provider", "Model", "Context limit", "Total tokens", "Usage", "Input tokens",
  "Output tokens", "Reasoning tokens", "Cache read", "Cache write", "User messages", "Assistant messages",
  "Total cost", "Created", "Last activity", "System prompt", "Tools", "Files",
];

function pad3(n) {
  if (n < 10) return `00${n}`;
  if (n < 100) return `0${n}`;
  return `${n}`;
}

// Twenty label/value/bar rows, values computed per build as a stats tab's would be.
function panel20(seed) {
  const out = new Array(20);
  for (let i = 0; i < 20; i += 1) {
    const id = i + 1;
    const value = (id * 7919 + seed * 31) % 100000;
    const thousands = Math.floor(value / 1000);
    const rem = value % 1000;
    out[i] = ui.row({ key: id, w: "full", h: 24, px: 16, gap: 8, align: "center" }, [
      ui.text(LABELS[i], { size: 12, color: "text-secondary", w: 140 }),
      ui.text(`${thousands},${pad3(rem)}`, { size: 12, grow: 1, mono: true }),
      ui.box({ w: 80, h: 4, radius: 2, fill: "separator" }, [
        ui.box({ w: (value % 100) * 0.8, h: 4, radius: 2, fill: ui.hex("#009fff") }),
      ]),
    ]);
  }
  return ui.col({ key: "panel20", w: "full", py: 8 }, out);
}

module.exports = {
  items,
  shuffle,
  row,
  panel20,
};