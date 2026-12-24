// What is behind the status light. One question: if I press the key now, what do I get?
import { useEffect, useRef, type ReactNode } from "react";
import { Icon } from "../kit/icons";
import { Lamp } from "../kit/Lamp";
import { Popover } from "../kit/Popover";
import { useLibrary } from "../state/library";
import { question } from "../state/question";
import { isRecording, pause, startRecorderAgain, switchReplay, telemetry, useHealth } from "../state/recorder";
import { useStore } from "../state/store";
import { openSettings, showRecorder } from "../state/view";
import type { HealthFix, HealthProblem, RecorderHealth, RecorderReport } from "../types";
import { Acts, Quietly } from "./Acts";
import { Holds } from "./Holds";
import { Since } from "./Since";
import { useReport } from "./useReport";
import { lateLine, storageLine, usesLine } from "./words";
import "./recorder.css";

export function RecorderPanel() {
  const report = useReport();
  return report === undefined ? null : <Panel report={report} />;
}

function Panel({ report }: { report: RecorderReport | null }) {
  const lamp = useRef(document.getElementById("lamp"));
  const box = useRef<HTMLDivElement>(null);
  const health = useHealth();
  const outlook = useLibrary((l) => l.outlook);
  useEffect(() => box.current?.focus({ preventScroll: true }), []);

  const { problems } = health;
  // A card that cannot record at all: nothing here would help.
  const noCard = problems.some((p) => p.code === "no_card");
  // Often the state is the first problem in the same words.
  const saidBelow = health.line !== "" && problems.some((p) => p.text.startsWith(health.line));
  const folderAway = problems.some((p) => p.fix === "clips_folder");
  // The save would fail, whatever the replay holds.
  const holds = health.target_secs > 0 && health.lamp !== "stopped" && (isRecording(health) || health.ready_secs >= 1);
  const paused = useStore(telemetry, (t) => t?.state === "paused");
  const since = report && report.since_ms !== null ? { ...report, since_ms: report.since_ms } : null;
  const uses = report && !noCard ? usesLine(report) : "";
  const late = report && lateLine(report);
  const facts: [string, ReactNode][] = [
    ["Picture", isRecording(health) && report?.picture],
    ["Frames", late],
    ["Storage", outlook && !folderAway && storageLine(outlook)],
    ["LumaClip itself uses", uses],
  ];
  return (
    <Popover
      anchor={lamp}
      className="rec"
      label="Recorder"
      // An answer to a question that was asked from in here is no click elsewhere.
      onClose={() => question.get() === null && showRecorder(false)}
    >
      <div ref={box} tabIndex={-1}>
        <header>
          <Lamp health={health} size={44} />
          <div>
            <h2 className="cut" title={health.title}>
              {health.title}
            </h2>
            {!saidBelow && <p className="soft">{health.line}</p>}
          </div>
          <button
            type="button"
            className="btn plain square"
            aria-label="Close"
            title="Close (Esc)"
            onClick={() => showRecorder(false)}
          >
            <Icon name="close" />
          </button>
        </header>
        {problems.length > 0 && (
          <ul className="rec-problems">
            {problems.map((p, i) => (
              <Problem key={p.code} problem={p} stopped={health.lamp === "stopped"} first={i === 0} />
            ))}
          </ul>
        )}
        {holds && <Holds health={health} report={report} paused={paused} />}
        {!holds && !noCard && <Idle health={health} paused={paused} />}
        {since && <Since report={since} closed={health.lamp === "closed"} />}
        {facts.some(([, text]) => text) && (
          <section>
            <dl>
              {facts.map(
                ([what, text]) =>
                  text && (
                    <div key={what}>
                      <dt>{what}</dt>
                      <dd>{text}</dd>
                    </div>
                  )
              )}
            </dl>
          </section>
        )}
        {!noCard && <Acts health={health} paused={paused} />}
        {!noCard && health.lamp !== "off" && <Quietly health={health} />}
      </div>
    </Popover>
  );
}

const FIXES: Record<HealthFix, { label: string; run: () => void }> = {
  restart_recorder: { label: "Start the recorder again", run: () => void startRecorderAgain() },
  sound_settings: { label: "Sound settings", run: () => openSettings("sound") },
  key_settings: { label: "Choose another key", run: () => openSettings("keys") },
  picture_settings: { label: "Picture settings", run: () => openSettings("recording") },
  privacy_settings: { label: "Privacy settings", run: () => openSettings("privacy") },
  clips_folder: { label: "Choose another folder", run: () => openSettings("storage", "clips-folder") },
};

function Problem({ problem, stopped, first }: { problem: HealthProblem; stopped: boolean; first: boolean }) {
  const fix = problem.fix ? FIXES[problem.fix] : null;
  return (
    <li>
      <span className={stopped ? "bad" : undefined}>
        <Icon name="warning" />
      </span>
      <span>{problem.text}</span>
      {fix && (
        <button type="button" className={stopped && first ? "btn main" : "btn"} onClick={fix.run}>
          {fix.label}
        </button>
      )}
    </li>
  );
}

/** Nothing that could be saved: what LumaClip waits for, and what one can do about it. */
function Idle({ health, paused }: { health: RecorderHealth; paused: boolean }) {
  if (paused) {
    return (
      <section className="rec-idle">
        <p>{health.game ?? "Your screen"} is not recorded until you start again, or until the next game.</p>
        <button type="button" className="btn main" onClick={() => void pause(false)}>
          Record again
        </button>
      </section>
    );
  }
  if (health.lamp === "waiting") {
    return (
      <section className="rec-idle">
        <p>LumaClip records by itself as soon as a game runs. Until then nothing is recorded.</p>
        <button type="button" className="btn" onClick={() => openSettings("recording", "always-games")}>
          My game is not recognised
        </button>
      </section>
    );
  }
  if (health.lamp === "off") {
    return (
      <section className="rec-idle">
        <p>With Instant Replay on, LumaClip always keeps the last minutes of a game, and one key saves them.</p>
        <button type="button" className="btn main" onClick={() => void switchReplay(true)}>
          Turn Instant Replay on
        </button>
      </section>
    );
  }
  return null;
}
