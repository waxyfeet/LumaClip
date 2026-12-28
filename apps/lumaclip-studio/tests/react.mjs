// Stands in for React where a part of the window is tested without a browser (window.mjs).
// `draw` gives the elements that would stand on the page, as plain objects. A part keeps its
// state while it is drawn, and its effects run after drawing, those of the parts in it first.
let part = null;

/** What the part being drawn keeps in this place. */
function kept(first) {
  const { places } = part;
  const at = part.next++;
  return (places[at] ??= first());
}
const same = (a, b) => a !== undefined && a.length === b?.length && a.every((v, i) => Object.is(v, b[i]));

export const useRef = (current) => kept(() => ({ current }));
export function useState(first) {
  const state = kept(() => ({ value: typeof first === "function" ? first() : first }));
  return [state.value, (to) => void (state.value = typeof to === "function" ? to(state.value) : to)];
}
export function useMemo(make, deps) {
  const memory = kept(() => ({}));
  if (!same(memory.deps, deps)) Object.assign(memory, { value: make(), deps });
  return memory.value;
}
export function useEffect(run, deps) {
  const effect = kept(() => ({}));
  if (same(effect.deps, deps)) return;
  effect.deps = deps;
  part.effects.push(() => {
    effect.end?.();
    effect.end = run();
  });
}
export const useLayoutEffect = useEffect;
export const useCallback = (f, deps) => useMemo(() => f, deps);
export const useDeferredValue = (value) => value;
export const useId = () => "id";
export const useSyncExternalStore = (_, get) => get();
export const createContext = (value) => {
  const context = { value };
  // Enough where only one of a kind stands on a page.
  return Object.assign(context, { Provider: ({ value, children }) => ((context.value = value), children) });
};
export const useContext = ({ value }) => value;
export const memo = (type) => type;
export const Fragment = ({ children }) => children;
export const jsx = (type, props, key) => ({ type, props, key });
export const jsxs = jsx;
export const flushSync = (f) => f();
export const createPortal = (children) => children;
export default {};

const inside = (el) => (Array.isArray(el) ? el.flatMap(inside) : el?.type ? [el, ...inside(el.props.children)] : []);
const words = (el) =>
  Array.isArray(el) ? el.map(words).join("") : el?.type ? words(el.props.children) : typeof el === "object" ? "" : String(el ?? "");

/**
 * Draws `<Part {...props} />`. `find` gives the elements of a kind with these words in them,
 * all or those in one element; `again` draws it anew, for what has changed since; `leave`
 * takes it off the page.
 */
export function draw(Part, props = {}) {
  let parts = new Map();
  const leave = (gone) => gone.forEach((p) => p.places.forEach((place) => place.end?.()));
  function show(el, where, there) {
    if (Array.isArray(el)) return el.map((e, i) => show(e, `${where}/${e?.key ?? i}`, there));
    if (el === null || typeof el !== "object") return el;
    if (typeof el.type !== "function") {
      return { ...el, props: { ...el.props, children: show(el.props.children, `${where}/`, there) } };
    }
    const id = `${where}<${el.type.name}>`;
    const mine = Object.assign(parts.get(id) ?? { places: [] }, { next: 0, effects: [] });
    there.set(id, mine);
    const outer = part;
    part = mine;
    const drawn = el.type(el.props);
    part = outer;
    const page = show(drawn, id, there);
    mine.effects.forEach((run) => run());
    return page;
  }
  let page;
  const again = (next = props) => {
    const there = new Map();
    props = next;
    page = show(jsx(Part, props), "", there);
    leave([...parts].filter(([id]) => !there.has(id)).map(([, p]) => p));
    parts = there;
  };
  again();
  return {
    again,
    find: (type, text = "", from = page) => inside(from).filter((el) => el.type === type && words(el).includes(text)),
    leave: () => leave([...parts.values()]),
  };
}
