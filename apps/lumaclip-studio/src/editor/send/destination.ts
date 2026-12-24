// Where the clip goes. The last choice stays for the next clip, while the window lives.
import { createStore } from "../../state/store";

export type Destination = "discord" | "shorts" | "youtube" | "file";

export const destination = createStore<Destination>("discord");
