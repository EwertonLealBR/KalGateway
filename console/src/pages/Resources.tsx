import { useCallback, useEffect, useState, type FormEvent } from "react";

import {
  createResource,
  deleteResource,
  listResources,
  replaceResource,
  type Resource,
} from "../api";
import { errorMessage } from "../format";
import type { KindPage } from "../kinds";

interface FormState {
  name: string;
  spec: string;
  creating: boolean;
}

export function Resources({ page }: { page: KindPage }) {
  const [resources, setResources] = useState<Resource[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [form, setForm] = useState<FormState | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState<string | null>(null);

  const reload = useCallback(async () => {
    setLoading(true);
    try {
      setResources(await listResources(page.kind));
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setLoading(false);
    }
  }, [page.kind]);

  useEffect(() => {
    void reload();
  }, [reload]);

  function openNew() {
    setNotice(null);
    setError(null);
    setForm({ name: "", spec: JSON.stringify(page.template, null, 2), creating: true });
  }

  function openEdit(resource: Resource) {
    setNotice(null);
    setError(null);
    setForm({ name: resource.name, spec: JSON.stringify(resource.spec, null, 2), creating: false });
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (form === null) {
      return;
    }
    const name = form.name.trim();
    if (name.length === 0) {
      setError("The name is required.");
      return;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(form.spec);
    } catch {
      setError("The spec is not valid JSON.");
      return;
    }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      setError("The spec must be a JSON object.");
      return;
    }

    setBusy(true);
    setError(null);
    try {
      if (form.creating) {
        await createResource(page.kind, name, parsed);
        setNotice("Created " + name + ".");
      } else {
        await replaceResource(page.kind, name, parsed);
        setNotice("Saved " + name + ".");
      }
      setForm(null);
      await reload();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function remove(name: string) {
    setBusy(true);
    setError(null);
    try {
      await deleteResource(page.kind, name);
      setConfirming(null);
      setNotice("Deleted " + name + ".");
      await reload();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <div className="page-head">
        <div>
          <h1>{page.title}</h1>
          <p>{page.description}</p>
        </div>
        <button className="button primary" onClick={openNew}>
          New {page.singular}
        </button>
      </div>

      {error !== null && (
        <div className="banner error" role="alert">
          <span className="word">Error.</span> {error}
        </div>
      )}
      {notice !== null && (
        <div className="banner success">
          <span className="word">Done.</span> {notice}
        </div>
      )}

      {form !== null && (
        <section className="card">
          <div className="card-head">
            <h2>{form.creating ? "New " + page.singular : "Edit " + form.name}</h2>
          </div>
          <div className="card-body">
            <form onSubmit={save}>
              <div className="field">
                <label htmlFor="resource-name">Name</label>
                <input
                  id="resource-name"
                  value={form.name}
                  readOnly={!form.creating}
                  onChange={(event) => setForm({ ...form, name: event.target.value })}
                />
                {!form.creating && (
                  <span className="hint">A resource keeps its name; replace it to rename.</span>
                )}
              </div>
              <div className="field">
                <label htmlFor="resource-spec">Spec</label>
                <textarea
                  id="resource-spec"
                  spellCheck={false}
                  value={form.spec}
                  onChange={(event) => setForm({ ...form, spec: event.target.value })}
                />
                <span className="hint">{page.hint}</span>
              </div>
              <div className="row">
                <button className="button primary" type="submit" disabled={busy}>
                  {busy ? "Saving…" : "Save " + page.singular}
                </button>
                <button
                  className="button"
                  type="button"
                  onClick={() => setForm(null)}
                  disabled={busy}
                >
                  Cancel
                </button>
              </div>
            </form>
          </div>
        </section>
      )}

      <section className="card">
        <div className="card-head">
          <h2>{page.title}</h2>
          <span className="mono">{resources.length}</span>
        </div>
        <div className="card-body flush">
          {resources.length === 0 ? (
            <div className="empty">
              {loading ? "Loading…" : "No " + page.title.toLowerCase() + " yet."}
            </div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Name</th>
                  {page.columns.map((column) => (
                    <th key={column.header}>{column.header}</th>
                  ))}
                  <th>Actions</th>
                </tr>
              </thead>
              <tbody>
                {resources.map((resource) => (
                  <tr key={resource.id}>
                    <td className="mono">{resource.name}</td>
                    {page.columns.map((column) => (
                      <td
                        key={column.header}
                        className={column.mono === true ? "mono" : undefined}
                      >
                        {column.value(resource)}
                      </td>
                    ))}
                    <td>
                      <div className="row">
                        <button className="button" onClick={() => openEdit(resource)}>
                          Edit
                        </button>
                        {confirming === resource.name ? (
                          <>
                            <button
                              className="button danger"
                              onClick={() => void remove(resource.name)}
                              disabled={busy}
                            >
                              Confirm delete
                            </button>
                            <button className="button" onClick={() => setConfirming(null)}>
                              Cancel
                            </button>
                          </>
                        ) : (
                          <button
                            className="button danger"
                            onClick={() => setConfirming(resource.name)}
                          >
                            Delete
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </section>
    </>
  );
}
