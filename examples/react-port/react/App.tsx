import React, { useEffect, useMemo, useRef, useState } from "react";

interface Item {
  id: number;
  title: string;
  sender: string;
  body: string;
  unread: boolean;
}

type LoadState =
  | { kind: "loading" }
  | { kind: "ready"; items: Item[] }
  | { kind: "error"; message: string };

const SEED_ITEMS: Item[] = [
  {
    id: 1,
    title: "Design review notes",
    sender: "Maya Lin",
    body: "Updated the spacing tokens and confirmed the narrow-viewport flex rules.",
    unread: true,
  },
  {
    id: 2,
    title: "Release checklist",
    sender: "Devon Brooks",
    body: "All headless tree snapshots are green; ready to cut the build.",
    unread: true,
  },
  {
    id: 3,
    title: "Accessibility audit",
    sender: "Priya Nair",
    body: "Verified modal focus return, Escape dismissal, and live-region alerts.",
    unread: false,
  },
  {
    id: 4,
    title: "Q4 roadmap sync",
    sender: "Sam Rivera",
    body: "Porting the inbox surface first, then moving on to settings and search.",
    unread: false,
  },
];

// Memoized row component (see `rune::memo` in src/lib.rs).
const InboxRow = React.memo(function InboxRow({
  item,
  selected,
  onSelect,
  buttonRef,
}: {
  item: Item;
  selected: boolean;
  onSelect: (id: number) => void;
  buttonRef: (el: HTMLButtonElement | null) => void;
}) {
  return (
    <button
      ref={buttonRef}
      type="button"
      role="option"
      aria-selected={selected}
      tabIndex={selected ? 0 : -1}
      onClick={() => onSelect(item.id)}
      className={selected ? "row row-selected" : "row"}
    >
      <span className="row-title">{item.title}</span>
      <span className="row-sender">{item.sender}</span>
      {item.unread && <span className="unread-dot" aria-label="Unread" />}
    </button>
  );
});

export default function App() {
  const [load, setLoad] = useState<LoadState>({ kind: "loading" });
  const [reloadNonce, setReloadNonce] = useState(0);
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftBody, setDraftBody] = useState("");
  const [formError, setFormError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");

  const newBtnRef = useRef<HTMLButtonElement | null>(null);
  const filterRef = useRef<HTMLInputElement | null>(null);
  const titleInputRef = useRef<HTMLInputElement | null>(null);
  const rowRefs = useRef<Map<number, HTMLButtonElement | null>>(new Map());
  const nextIdRef = useRef(5);

  // Async load with cancellation flag (see `App::on_ready` + `Latest` + `poll` in src/lib.rs).
  useEffect(() => {
    let cancelled = false;
    setLoad({ kind: "loading" });
    const timer = window.setTimeout(() => {
      if (cancelled) return;
      setLoad({ kind: "ready", items: SEED_ITEMS });
      setSelectedId(SEED_ITEMS[0].id);
    }, 80);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [reloadNonce]);

  // Autofocus the dialog title field when the modal opens.
  useEffect(() => {
    if (modalOpen) {
      titleInputRef.current?.focus();
    }
  }, [modalOpen]);

  const visibleItems = useMemo(() => {
    if (load.kind !== "ready") return [];
    const needle = query.trim().toLowerCase();
    if (!needle) return load.items;
    return load.items.filter(
      (item) =>
        item.title.toLowerCase().includes(needle) ||
        item.sender.toLowerCase().includes(needle) ||
        item.body.toLowerCase().includes(needle),
    );
  }, [load, query]);

  const selectedItem =
    visibleItems.find((item) => item.id === selectedId) ?? visibleItems[0] ?? null;

  function openModal() {
    setDraftTitle("");
    setDraftBody("");
    setFormError(null);
    setModalOpen(true);
  }

  function closeModal() {
    setModalOpen(false);
    setFormError(null);
    // Focus return (see `.focus_return("new-item")` in src/lib.rs).
    requestAnimationFrame(() => newBtnRef.current?.focus());
  }

  function handleListKeyDown(e: React.KeyboardEvent) {
    if (visibleItems.length === 0) return;
    const index = Math.max(
      0,
      visibleItems.findIndex((item) => item.id === selectedItem?.id),
    );
    let nextIndex: number | null = null;
    if (e.key === "ArrowDown") nextIndex = Math.min(index + 1, visibleItems.length - 1);
    else if (e.key === "ArrowUp") nextIndex = Math.max(index - 1, 0);
    else if (e.key === "Home") nextIndex = 0;
    else if (e.key === "End") nextIndex = visibleItems.length - 1;
    if (nextIndex !== null) {
      e.preventDefault();
      const target = visibleItems[nextIndex];
      setSelectedId(target.id);
      rowRefs.current.get(target.id)?.focus();
    }
  }

  function deleteSelected() {
    if (load.kind !== "ready" || !selectedItem) return;
    const idx = visibleItems.findIndex((item) => item.id === selectedItem.id);
    const remaining = load.items.filter((item) => item.id !== selectedItem.id);
    const nextVisible = visibleItems.filter((item) => item.id !== selectedItem.id);
    const nextTarget = nextVisible[idx] ?? nextVisible[idx - 1] ?? null;

    setLoad({ kind: "ready", items: remaining });
    setSelectedId(nextTarget ? nextTarget.id : null);
    setAnnouncement(`Deleted ${selectedItem.title}`);

    requestAnimationFrame(() => {
      if (nextTarget) rowRefs.current.get(nextTarget.id)?.focus();
      else filterRef.current?.focus();
    });
  }

  function submitNewItem(e: React.FormEvent) {
    e.preventDefault();
    const title = draftTitle.trim();
    if (!title) {
      setFormError("Title is required");
      setAnnouncement("Title is required");
      titleInputRef.current?.focus();
      return;
    }
    const id = nextIdRef.current++;
    const created: Item = {
      id,
      title,
      sender: "You",
      body: draftBody.trim() || "No description provided.",
      unread: true,
    };
    setLoad((prev) =>
      prev.kind === "ready"
        ? { kind: "ready", items: [created, ...prev.items] }
        : { kind: "ready", items: [created] },
    );
    setSelectedId(id);
    setModalOpen(false);
    setFormError(null);
    setAnnouncement(`Added ${title}`);
    requestAnimationFrame(() => rowRefs.current.get(id)?.focus());
  }

  return (
    <div className="app">
      <div className="sr-only" role="status" aria-live="assertive">
        {announcement}
      </div>

      <aside className="sidebar">
        <header className="toolbar">
          <h1>Inbox</h1>
          <div className="toolbar-actions">
            <button
              type="button"
              aria-label="Reload inbox"
              title="Reload inbox"
              onClick={() => setReloadNonce((n) => n + 1)}
            >
              Reload
            </button>
            <button ref={newBtnRef} type="button" onClick={openModal}>
              New item
            </button>
          </div>
        </header>

        <input
          ref={filterRef}
          type="search"
          aria-label="Filter items"
          placeholder="Filter items..."
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />

        {load.kind === "loading" && <p role="status">Loading inbox...</p>}

        {load.kind === "error" && (
          <div role="alert">
            <p>{load.message}</p>
            <button type="button" onClick={() => setReloadNonce((n) => n + 1)}>
              Retry
            </button>
          </div>
        )}

        {load.kind === "ready" && (
          <div
            role="listbox"
            aria-label="Inbox items"
            className="list"
            onKeyDown={handleListKeyDown}
          >
            {visibleItems.map((item) => (
              <InboxRow
                key={item.id}
                item={item}
                selected={selectedItem?.id === item.id}
                onSelect={setSelectedId}
                buttonRef={(el) => {
                  rowRefs.current.set(item.id, el);
                }}
              />
            ))}
          </div>
        )}
      </aside>

      <main className="detail">
        {selectedItem ? (
          <>
            <h2>{selectedItem.title}</h2>
            <p className="sender">From {selectedItem.sender}</p>
            <p className="body">{selectedItem.body}</p>
            <button type="button" onClick={deleteSelected}>
              Delete
            </button>
          </>
        ) : (
          <p>Select an item to read it.</p>
        )}
      </main>

      {modalOpen && (
        <div
          className="backdrop"
          onClick={closeModal}
          onKeyDown={(e) => {
            if (e.key === "Escape") closeModal();
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="modal-title"
            className="dialog"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="modal-title">New item</h2>
            <form onSubmit={submitNewItem}>
              <input
                ref={titleInputRef}
                aria-label="Title"
                aria-invalid={formError !== null}
                aria-describedby={formError ? "title-error" : undefined}
                placeholder="Item title"
                value={draftTitle}
                onChange={(e) => {
                  setDraftTitle(e.target.value);
                  if (formError) setFormError(null);
                }}
              />
              {formError && (
                <p id="title-error" role="alert">
                  {formError}
                </p>
              )}
              <input
                aria-label="Notes"
                placeholder="Notes (optional)"
                value={draftBody}
                onChange={(e) => setDraftBody(e.target.value)}
              />
              <div className="dialog-actions">
                <button type="button" onClick={closeModal}>
                  Cancel
                </button>
                <button type="submit">Create</button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}