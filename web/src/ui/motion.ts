// A page's newer answer replacing what it showed (Android's `itemMotion`): kept items move to their new
// places, new ones fade in, gone ones fade out. nori's Motion setting (the `still` class) makes each direct.
import { flip } from "svelte/animate";
import { cubicOut } from "svelte/easing";
import { fade, fly } from "svelte/transition";
import { ask } from "../rpc";

/** nori's Motion setting asks for less. */
export const still = () => document.documentElement.classList.contains("still");

/** The core's timings for a page still reading (crates/web `page_timings`), read once at start: a read
 * answering within `quickLoadMs` is shown without placeholders; what a page read fades in over them in
 * `easeInMs`. Their shimmer's pass is the page's `--sheen-ms`. */
export const timings = { quickLoadMs: 0, easeInMs: 0 };

export async function readTimings() {
  const t = JSON.parse(await ask<string>("page_timings")) as typeof timings & { sheenMs: number };
  timings.quickLoadMs = t.quickLoadMs;
  timings.easeInMs = t.easeInMs;
  document.documentElement.style.setProperty("--sheen-ms", `${t.sheenMs}ms`);
}

/** `animate:settle` on a keyed each block's element. */
export const settle = (node: Element, places: { from: DOMRect; to: DOMRect }) => flip(node, places, { duration: still() ? 0 : 320, easing: cubicOut });

/** `transition:come` on the same element. */
export const come = (node: Element) => fade(node, { duration: still() ? 0 : 180 });

/** `in:arrive={{ way }}` on a first-run page: it comes a little from the side moved toward (1 forward, -1 back). */
export const arrive = (node: Element, { way }: { way: number }) => fly(node, { x: 40 * way, duration: still() ? 0 : 260, easing: cubicOut });
