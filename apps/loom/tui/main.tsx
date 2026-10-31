/**
 * main.tsx — the loom TUI shell: a chat loop over `loom serve`.
 *
 * Loom is the backend authority (session, budget, render_ui contract);
 * this frontend only renders what /api/chat returns. Reference
 * implementation — NOT yet run.
 *
 *   bun install
 *   loom serve --provider-config provider.json   # in another terminal
 *   LOOM_SERVE=http://127.0.0.1:7512 bun run main.tsx
 */
import { useEffect, useState } from "react";
import { render, Box, Text } from "@opentui/react";
import { renderHiccup, type Hiccup } from "./hiccup";

const SERVE = process.env.LOOM_SERVE ?? "http://127.0.0.1:7512";

interface Turn {
  who: "you" | "loom" | "err";
  text: string;
  ui?: Hiccup;
  cost?: number | null;
}

async function ask(message: string): Promise<Turn> {
  const r = await fetch(`${SERVE}/api/chat`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ message }),
  });
  const data = await r.json();
  if (data.error) return { who: "err", text: data.error };
  return { who: "loom", text: data.reply, ui: data.ui, cost: data.cost_micros };
}

function App() {
  const [turns, setTurns] = useState<Turn[]>([]);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    // TODO: replace readline with @opentui's <input> widget once the
    // reference is run against a real @opentui version.
    const rl = require("node:readline");
    const iface = rl.createInterface({ input: process.stdin });
    iface.on("line", async (line: string) => {
      const text = line.trim();
      if (!text) return;
      setBusy(true);
      setTurns((t) => [...t, { who: "you", text }]);
      try {
        const turn = await ask(text);
        setTurns((t) => [...t, turn]);
      } catch (e) {
        setTurns((t) => [...t, { who: "err", text: String(e) }]);
      }
      setBusy(false);
    });
  }, []);

  return (
    <box flexDirection="column" height="100%">
      <text fg="#8f8fa3">loom tui — {SERVE} (Ctrl-C exits)</text>
      <box flexDirection="column" flexGrow={1}>
        {turns.map((turn, i) => (
          <box key={i} flexDirection="column">
            <Text fg={turn.who === "you" ? "#7aa2f7" : turn.who === "err" ? "#f87171" : "#d6d6de"}>
              {turn.who === "you" ? "you» " : "loom» "}{turn.text}
            </Text>
            {turn.ui ? renderHiccup(turn.ui) : null}
            {turn.cost ? <Text fg="#565664">  ({turn.cost} micros)</Text> : null}
          </box>
        ))}
        {busy ? <Text fg="#8f8fa3">…</Text> : null}
      </box>
    </box>
  );
}

render(<App />);
