// Sending the copy to a Discord channel. What is posted, and who will see it, is read
// before it goes out, and exactly that is sent.
import { useEffect, useRef, useState } from "react";
import { JobButton } from "../../kit/controls";
import { useDiscordLimit } from "../../kit/DiscordLimit";
import { Icon } from "../../kit/icons";
import { Menu, Popover } from "../../kit/Popover";
import { useConfig } from "../../state/config";
import { jobs, openPost } from "../../state/jobs";
import { openSettings } from "../../state/view";
import type { DiscordWebhookTarget } from "../../types";
import { ownName } from "../../utils/clips";
import { useClip, useOpen } from "../open";

/** What Discord takes. */
const LONGEST_TEXT = 2000;

const hash = (channel: DiscordWebhookTarget) => `#${channel.name.replace(/^#/, "")}`;

export function Post() {
  const channels = useConfig()?.upload.discord_webhooks ?? [];
  const button = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const [chosen, setChosen] = useState<DiscordWebhookTarget | null>(null);
  if (channels.length === 0) {
    return (
      <button type="button" className="btn" title="Send clips straight to a channel of your server" onClick={() => openSettings("sharing")}>
        Add a channel
      </button>
    );
  }
  const only = channels.length === 1 ? channels[0] : null;
  const channel = chosen ?? only;
  const close = () => {
    setOpen(false);
    setChosen(null);
  };
  return (
    <>
      <button ref={button} type="button" className="btn" aria-haspopup={only ? "dialog" : "menu"} aria-expanded={open} onClick={() => (open ? close() : setOpen(true))}>
        <span className="cut">{only ? `Post in ${hash(only)}` : "Post in a channel"}</span>
        {!only && <Icon name="down" size={14} />}
      </button>
      {open && !channel && (
        <Menu
          anchor={button}
          label="Channel"
          onClose={() => setOpen(false)}
          items={channels.map((c) => ({
            label: hash(c),
            icon: "send",
            run: () => {
              setChosen(c);
              setOpen(true);
            },
          }))}
        />
      )}
      {open && channel && (
        <Popover anchor={button} className="ed-panel ed-post" label={`Post in ${hash(channel)}`} onClose={close}>
          <PostPanel channel={channel} />
        </Popover>
      )}
    </>
  );
}

function PostPanel({ channel }: { channel: DiscordWebhookTarget }) {
  const { session } = useOpen();
  const clip = useClip();
  const limit_mb = useDiscordLimit();
  // Never the title of the game's window: it can hold more than the game's name.
  const [caption, setCaption] = useState(() => ownName(clip) ?? clip.game_name);
  const text = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    text.current?.focus();
    text.current?.select();
  }, []);
  return (
    <>
      <h3>Post in {hash(channel)}</h3>
      <label>
        <span className="small soft">This text stands above the clip</span>
        <textarea
          ref={text}
          rows={3}
          maxLength={LONGEST_TEXT}
          value={caption}
          onChange={(e) => setCaption(e.target.value)}
        />
      </label>
      <p className="small soft">Everybody who can read {hash(channel)} will see the text and the clip.</p>
      <JobButton
        className="btn main"
        icon="send"
        done="Posted"
        // Started, or told, before this panel was closed and opened again: not a second time.
        known={openPost(jobs.get(), clip.id, channel.id)?.id}
        request={() => ({
          kind: "post_to_channel",
          clip_ids: [clip.id],
          edit: session.now,
          limit_mb,
          webhook_id: channel.id,
          caption,
        })}
      >
        Post
      </JobButton>
    </>
  );
}
