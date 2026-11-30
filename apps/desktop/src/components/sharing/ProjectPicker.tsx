import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { plural } from "../../format";
import type { LocalProject } from "../../types";
import { Icon } from "../ui/Icon";
import { Scroll } from "../ui/layout";
import { filterBy, Highlight, SearchField } from "../ui/search";
import { isScratch } from "./projects";

/** Said wherever "All projects" is offered. */
export const ALL_PROJECTS_HINT = "New ones too";

type Item = { kind: "all" } | { kind: "project"; project: LocalProject };

const ALL: Item = { kind: "all" };

/**
 * A row button that opens, in place, a search over `projects`. Typing narrows the list, arrows
 * move, Enter picks, Escape closes and hands focus back to the button. With `onPickAll`, "All
 * projects" is the first option. `chip`: the button is a chip among others, not a row.
 */
export function ProjectPicker({
  label,
  projects,
  onPick,
  onPickAll,
  chip = false,
}: {
  label: string;
  chip?: boolean;
  /** To pick from, in the order to list them. */
  projects: LocalProject[];
  onPick: (id: string) => void;
  onPickAll?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const refocus = useRef(false);
  useEffect(() => {
    if (open || !refocus.current) return;
    refocus.current = false;
    trigger.current?.focus();
  }, [open]);

  if (open) {
    return (
      <Picker
        label={label}
        items={[...(onPickAll ? [ALL] : []), ...projects.map((project): Item => ({ kind: "project", project }))]}
        onPick={(item) => {
          setOpen(false);
          if (item.kind === "all") onPickAll?.();
          else onPick(item.project.id);
        }}
        onClose={(returnFocus) => {
          refocus.current = returnFocus;
          setOpen(false);
        }}
      />
    );
  }
  if (chip) {
    return (
      <button ref={trigger} type="button" className="chip is-new" aria-expanded={false} onClick={() => setOpen(true)}>
        <Icon name="plus" size={12} /> {label}
      </button>
    );
  }
  return (
    <button ref={trigger} type="button" className="btn btn-key pick-trigger is-row" aria-expanded={false} onClick={() => setOpen(true)}>
      <Icon name="plus" size={14} />
      {label}
      <span className="spacer" />
      <span className="pick-count num">{plural(projects.length, "project")}</span>
      <Icon name="down" size={12} />
    </button>
  );
}

const titleOf = (item: Item) => (item.kind === "all" ? "All projects" : item.project.title);
const keyOf = (item: Item) => (item.kind === "all" ? "all" : item.project.id);

function Picker({
  label,
  items,
  onPick,
  onClose,
}: {
  label: string;
  items: Item[];
  onPick: (item: Item) => void;
  onClose: (returnFocus: boolean) => void;
}) {
  const id = useId();
  const panel = useRef<HTMLDivElement>(null);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const results = filterBy(items, titleOf, query);
  const current = results[Math.min(active, results.length - 1)];
  const optionId = (item: Item) => `${id}-${keyOf(item)}`;
  const activeId = current ? optionId(current.item) : undefined;

  useLayoutEffect(() => {
    panel.current?.scrollIntoView({ block: "nearest" });
  }, []);
  // Only when the highlight moves: a list scrolled by hand stays where it was put.
  useLayoutEffect(() => {
    if (activeId) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" });
  }, [activeId]);

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
    if (step) {
      e.preventDefault();
      setActive(Math.max(0, Math.min(results.length - 1, active + step)));
    } else if (e.key === "Enter" && current) {
      e.preventDefault();
      onPick(current.item);
    } else if (e.key === "Escape") {
      // ahead of SubHeader's Escape, which would leave the view
      e.preventDefault();
      onClose(true);
    }
  };

  return (
    <div
      ref={panel}
      className="card picker"
      // Clicks inside keep focus in the field; leaving it any other way closes the picker.
      onMouseDown={(e) => e.target instanceof HTMLInputElement || e.preventDefault()}
      onBlur={(e) => panel.current?.contains(e.relatedTarget) || onClose(false)}
    >
      <div className="picker-head">
        <SearchField
          autoFocus
          role="combobox"
          aria-label={label}
          aria-expanded
          aria-controls={results.length ? `${id}-list` : undefined}
          aria-autocomplete="list"
          aria-activedescendant={activeId}
          placeholder="Find a project"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setActive(0);
          }}
          onKeyDown={onKeyDown}
        />
        <button type="button" className="btn btn-icon" aria-label="Close" onClick={() => onClose(true)}>
          <Icon name="close" size={14} />
        </button>
      </div>
      {results.length ? (
        <Scroll className="pick-scroll">
          <ul id={`${id}-list`} role="listbox" aria-label="Projects" className="pick-list">
            {results.map(({ item, hits }, i) => {
              const on = item === current.item;
              const apart = item.kind === "project" && isScratch(item.project) && !query;
              const chats = item.kind === "project" ? item.project.threads.filter((t) => !t.archived).length : 0;
              return (
                <li
                  key={keyOf(item)}
                  id={optionId(item)}
                  role="option"
                  aria-selected={on}
                  className={`pick-option${apart ? " is-apart" : ""}${item.kind === "all" ? " is-all" : ""}`}
                  onMouseMove={() => on || setActive(i)}
                  onClick={() => onPick(item)}
                >
                  <Icon name={on ? "plus" : "folder"} size={14} />
                  <span className="pick-name truncate">
                    <Highlight text={titleOf(item)} hits={hits} />
                  </span>
                  <span className="pick-meta num">
                    {item.kind === "all" ? ALL_PROJECTS_HINT : chats ? plural(chats, "chat") : "No chats"}
                    {apart ? " outside projects" : null}
                  </span>
                </li>
              );
            })}
          </ul>
        </Scroll>
      ) : (
        <p className="pick-empty hint" role="status">
          No project matches “{query.trim()}”.
        </p>
      )}
    </div>
  );
}
