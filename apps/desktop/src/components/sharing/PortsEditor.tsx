import { useId, useState, type FormEvent } from "react";
import { Icon } from "../ui/Icon";

/** Ports shared by hand: removable keycaps plus an "add" field. */
export function PortsEditor({ ports, onChange }: { ports: number[]; onChange: (ports: number[]) => void }) {
  const id = useId();
  const [draft, setDraft] = useState("");
  const port = Number(draft);
  const valid = /^\d+$/.test(draft) && port >= 1 && port <= 65535;
  const duplicate = valid && ports.includes(port);
  const invalid = draft !== "" && (!valid || duplicate);

  const add = (e: FormEvent) => {
    e.preventDefault();
    if (!valid || duplicate) return;
    onChange([...ports, port].sort((a, b) => a - b));
    setDraft("");
  };

  return (
    <div className="extra-ports">
      <div className="opt-label" id={`${id}-label`}>
        <Icon name="plus" size={14} />
        Extra ports
      </div>
      <p className="opt-hint">Share any other local port, e.g. a local API or dev server.</p>
      {ports.length > 0 ? (
        <ul className="port-chips">
          {ports.map((p) => (
            <li key={p} className="port-chip mono">
              :{p}
              <button
                type="button"
                className="port-chip-remove"
                aria-label={`Stop sharing port ${p}`}
                onClick={() => onChange(ports.filter((x) => x !== p))}
              >
                <Icon name="close" size={12} />
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      <form className="field-row" onSubmit={add}>
        <input
          className="input mono"
          inputMode="numeric"
          placeholder="Port, e.g. 8080"
          aria-labelledby={`${id}-label`}
          aria-invalid={invalid}
          aria-describedby={duplicate ? `${id}-dup` : undefined}
          value={draft}
          onChange={(e) => setDraft(e.target.value.trim())}
        />
        <button type="submit" className="btn btn-key btn-sm" disabled={!valid || duplicate}>
          Add
        </button>
      </form>
      {duplicate ? (
        <p id={`${id}-dup`} className="field-hint is-problem">
          <Icon name="alert" size={12} /> Already shared.
        </p>
      ) : null}
    </div>
  );
}
