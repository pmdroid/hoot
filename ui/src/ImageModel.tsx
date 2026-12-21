import { useState, type FormEvent } from "react";
import { Notice, useDashboard } from "./shared";
import type { Settings } from "./types";

type ImageModelOption = { id: string; name: string };

/**
 * The workspace's image model, picked separately from the chat model. With
 * none picked, Hoot makes no pictures. Saving a model checks its listed price
 * against the price cap and makes no paid request.
 */
export function ImageModelSettings() {
  const { settings, session, request, write, navigate, busy, reload } = useDashboard();
  const saved = settings.image_generation;
  const [models, setModels] = useState<ImageModelOption[]>();
  const [loading, setLoading] = useState(false);
  const [choice, setChoice] = useState(saved?.model ?? "");
  const [error, setError] = useState<unknown>();
  const admin = session.role === "owner" || session.role === "admin";
  const dirty = choice !== (saved?.model ?? "");

  async function load() {
    if (loading) return;
    setLoading(true);
    setError(undefined);
    try {
      const listed = await request<{ models: ImageModelOption[] }>("image-models", {});
      setModels(listed.models);
    } catch (failure) {
      setError(failure);
    } finally {
      setLoading(false);
    }
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!saved || !dirty || busy) return;
    setError(undefined);
    try {
      const updated = await write(() =>
        request<Settings>("settings/image-model", {
          revision: settings.revision,
          model: choice || null,
        }),
      );
      navigate(
        "intelligence",
        choice ? "Image model saved." : "Image generation is off for this workspace.",
        updated,
      );
    } catch (failure) {
      setError(failure);
    }
  }

  if (!saved) return null;
  const cap = "$" + (saved.price_cap_micro_usd / 1_000_000).toFixed(2);
  // The saved model stays selectable when the current list no longer has it.
  const options =
    saved.model && !models?.some((model) => model.id === saved.model)
      ? [{ id: saved.model, name: saved.model }, ...(models ?? [])]
      : (models ?? []);
  return (
    <section className="panel pad stack" aria-labelledby="image-model-heading">
      <h2 id="image-model-heading">Image generation</h2>
      <p>
        Hoot can make a picture from a text prompt when someone asks for one. Each picture is a paid
        request on this OpenRouter key, and so is each Regenerate. Only the prompt is sent, and
        nobody is asked to approve a picture first.
      </p>
      <p>
        {saved.model ? (
          <>
            Currently using <code>{saved.model}</code>.
          </>
        ) : (
          "Currently off. No image model is picked."
        )}
      </p>
      <small>
        Limits: up to {cap} for one picture, and {saved.per_channel_per_day} pictures per channel in
        24 hours. Each channel also needs its Image generation permission turned on.
      </small>
      {admin && (
        <form className="stack" onSubmit={save}>
          <fieldset className="stack" disabled={busy}>
            {models ? (
              <label>
                Image model
                <select value={choice} onChange={(event) => setChoice(event.target.value)}>
                  <option value="">Off</option>
                  {options.map((model) => (
                    <option key={model.id} value={model.id}>
                      {model.name === model.id ? model.id : model.name + " (" + model.id + ")"}
                    </option>
                  ))}
                </select>
              </label>
            ) : (
              <button type="button" className="button" onClick={() => void load()}>
                {loading ? "Loading image models…" : "Choose an image model"}
              </button>
            )}
            {models && (
              <small>
                Only models that can return one square PNG are listed. Saving checks the model's
                listed price against the limit and makes no paid request.
              </small>
            )}
            {models && (
              <button className="button primary" type="submit" disabled={!dirty}>
                Save image model
              </button>
            )}
          </fieldset>
          <Notice error={error} message="" good={false} />
          {Boolean(error) && (
            <button type="button" className="link" onClick={() => void reload()}>
              Reload settings
            </button>
          )}
        </form>
      )}
    </section>
  );
}
