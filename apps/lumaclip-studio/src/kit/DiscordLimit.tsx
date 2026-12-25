import { useRef, useState } from "react";
import { changeConfig, useConfig } from "../state/config";
import { toastError } from "../state/toasts";
import { openSettings } from "../state/view";
import { SIZE_CHOICES_MB } from "../utils/exports";
import { Menu } from "./Popover";

/** What new installs start with, and what a free account takes. */
const FREE_MB = 20;
/** What a free account took until August 2026. */
const OLD_FREE_MB = 10;

const WHOSE: Record<number, string> = {
  [FREE_MB]: "Free Discord",
  50: "Nitro Basic",
  100: "A fully boosted server",
};

/** The size every copy for Discord is made for. */
export const useDiscordLimit = () => useConfig()?.upload.default_discord_limit_mb ?? FREE_MB;

const setLimit = (mb: number) =>
  void changeConfig((c) => {
    c.upload.default_discord_limit_mb = mb;
  }).catch((e) => toastError("The size was not changed", e));

/** "Free Discord, 20 MB": says for which size copies are made; a click changes it. */
export function DiscordLimit() {
  const limit = useDiscordLimit();
  const button = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const sizes = SIZE_CHOICES_MB.includes(limit) ? SIZE_CHOICES_MB : [...SIZE_CHOICES_MB, limit].sort((a, b) => a - b);
  return (
    <>
      <button
        ref={button}
        type="button"
        className="link"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        {WHOSE[limit] ? `${WHOSE[limit]}, ${limit} MB` : `Up to ${limit} MB`}
      </button>
      {open && (
        <Menu
          anchor={button}
          align="right"
          label="What your Discord takes"
          onClose={() => setOpen(false)}
          items={[
            ...sizes.map((mb) => ({
              label: `${mb} MB`,
              note: WHOSE[mb],
              checked: mb === limit,
              run: () => setLimit(mb),
            })),
            null,
            { label: "Another size", icon: "gear", run: () => openSettings("sharing", "discord-size") },
          ]}
        />
      )}
    </>
  );
}

/** For who still has the old limit: one line that takes the new one. Nothing for others. */
export function OldLimitHint() {
  if (useDiscordLimit() !== OLD_FREE_MB) return null;
  return (
    <p className="small soft">
      Discord takes {FREE_MB} MB since August 2026.{" "}
      <button type="button" className="link" onClick={() => setLimit(FREE_MB)}>
        Use {FREE_MB} MB
      </button>
    </p>
  );
}
