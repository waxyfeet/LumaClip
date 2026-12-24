import { useState } from "react";
import { addDiscordChannel, removeDiscordChannel } from "../api";
import { Icon } from "../kit/icons";
import { readConfig } from "../state/config";
import { ask } from "../state/question";
import { sentence, toastError } from "../state/toasts";
import type { DiscordWebhookTarget } from "../types";
import { CUSTOM_SIZE_MAX_MB, CUSTOM_SIZE_MIN_MB, SIZE_CHOICES_MB } from "../utils/exports";
import { useForm } from "./form";
import { OwnNumber } from "./OwnNumber";
import { Part, Row } from "./Row";

const WHOSE: Record<number, string> = {
  10: "Free, until August 2026",
  20: "Free",
  50: "Nitro Basic",
  100: "A fully boosted server",
};

export function SharingPart() {
  const { draft, change } = useForm();
  return (
    <Part id="sharing">
      <Row id="discord-size">
        <OwnNumber
          label="My Discord takes"
          value={draft.upload.default_discord_limit_mb}
          onChange={(mb) => change((d) => (d.upload.default_discord_limit_mb = mb))}
          options={SIZE_CHOICES_MB.map((mb) => ({ value: mb, name: `${mb} MB`, note: WHOSE[mb] }))}
          another={{ name: "Another size", min: CUSTOM_SIZE_MIN_MB, max: CUSTOM_SIZE_MAX_MB, unit: "MB" }}
          format={(mb) => `${mb} MB`}
        />
      </Row>
      <ChannelsRow />
    </Part>
  );
}

/**
 * Their addresses lie in Windows' own store and not in the settings, so they are added and
 * removed at once and do not wait for Save.
 */
function ChannelsRow() {
  const channels = useForm().saved.upload.discord_webhooks;
  const [isAdding, setAdding] = useState(false);

  const remove = async ({ id, name }: DiscordWebhookTarget) => {
    const sure = await ask({
      title: `Remove "${name}"?`,
      text: "LumaClip forgets its address at once, not only with Save. To post there again you need the address again.",
      yes: "Remove it",
      danger: true,
    });
    if (!sure) return;
    try {
      await removeDiscordChannel(id);
      await readConfig();
    } catch (e) {
      toastError(`"${name}" is still there`, e);
    }
  };

  return (
    <Row
      id="channels"
      note={
        channels.length > 0
          ? "Only when you press Post. Adding and removing counts at once"
          : "None yet. Clips go there only when you press Post"
      }
      below={
        (channels.length > 0 || isAdding) && (
          <>
            {channels.length > 0 && (
              <ul className="set-entries">
                {channels.map((c) => (
                  <li key={c.id} data-warning={!c.has_secret || undefined}>
                    <span className="cut" title={c.has_secret ? c.name : `${c.name}: its address is gone. Remove it and add it again`}>
                      {c.name}
                    </span>
                    <button type="button" aria-label={`Remove ${c.name}`} title="Remove" onClick={() => void remove(c)}>
                      <Icon name="close" size={14} />
                    </button>
                  </li>
                ))}
              </ul>
            )}
            {isAdding && <AddChannel onDone={() => setAdding(false)} />}
          </>
        )
      }
    >
      {!isAdding && (
        <button type="button" className="set-value" onClick={() => setAdding(true)}>
          Add a channel
        </button>
      )}
    </Row>
  );
}

function AddChannel({ onDone }: { onDone: () => void }) {
  const [name, setName] = useState("");
  const [address, setAddress] = useState("");
  const [busy, setBusy] = useState(false);
  const [why, setWhy] = useState<string | null>(null);
  const add = async () => {
    setBusy(true);
    setWhy(null);
    try {
      await addDiscordChannel(name.trim(), address.trim());
      await readConfig();
      onDone();
    } catch (e) {
      setWhy(sentence(e));
      setBusy(false);
    }
  };
  return (
    <form
      className="set-channel"
      onSubmit={(e) => {
        e.preventDefault();
        if (name.trim() && address.trim() && !busy) void add();
      }}
    >
      <label>
        Name
        <input
          type="text"
          autoFocus
          maxLength={60}
          placeholder="#clips"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      </label>
      <label>
        Address
        <input
          type="password"
          autoComplete="off"
          spellCheck={false}
          placeholder="https://discord.com/api/webhooks/..."
          value={address}
          onChange={(e) => setAddress(e.target.value)}
        />
      </label>
      <p className="small dim">
        In Discord: the channel's settings, Integrations, Webhooks, New Webhook, Copy Webhook URL. Whoever has this
        address can post there, so Windows keeps it safe for LumaClip.
      </p>
      {why && (
        <p className="small bad" role="alert">
          {why}
        </p>
      )}
      <div className="row">
        <button type="submit" className="set-value" disabled={!name.trim() || !address.trim() || busy}>
          {busy ? "Adding" : "Add this channel"}
        </button>
        <button type="button" className="set-value plain" onClick={onDone}>
          Cancel
        </button>
      </div>
    </form>
  );
}
