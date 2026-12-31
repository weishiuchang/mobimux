// Small line icons for buttons, drawn here so they follow the text colour. Each button that
// shows one also carries a title and an aria-label.

const SVG = "http://www.w3.org/2000/svg";

function icon(paths: string[], circles: [number, number, number][] = []): SVGSVGElement {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "ico");
  svg.setAttribute("aria-hidden", "true");
  for (const d of paths) {
    const p = document.createElementNS(SVG, "path");
    p.setAttribute("d", d);
    svg.append(p);
  }
  for (const [cx, cy, r] of circles) {
    const c = document.createElementNS(SVG, "circle");
    c.setAttribute("cx", String(cx));
    c.setAttribute("cy", String(cy));
    c.setAttribute("r", String(r));
    svg.append(c);
  }
  return svg;
}

type SolidPath = string | { d: string; evenodd?: boolean };

/** A filled icon: solid shapes in the text colour, for marks too small to read as line drawings.
 * `evenodd` paths cut their inner subpaths out, for a pupil or a slot. */
function solidIcon(paths: SolidPath[], circles: [number, number, number][] = []): SVGSVGElement {
  const svg = icon([], circles);
  svg.classList.add("solid");
  for (const path of paths) {
    const p = document.createElementNS(SVG, "path");
    p.setAttribute("d", typeof path === "string" ? path : path.d);
    if (typeof path !== "string" && path.evenodd) p.setAttribute("fill-rule", "evenodd");
    svg.append(p);
  }
  return svg;
}

/** A chevron pointing down: to the latest message. */
export const chevronDownIcon = () => icon(["M5 9l7 7 7-7"]);
/** A chevron pointing up: to the user's previous prompt. */
export const chevronUpIcon = () => icon(["M5 15l7-7 7 7"]);
/** A dot: to the start of the message on screen. */
export const dotIcon = () => icon([], [[12, 12, 4]]);
/** Two chevrons pointing up: to the start of the conversation. */
export const chevronsUpIcon = () => icon(["M5 12l7-7 7 7", "M5 19l7-7 7 7"]);

/** A padlock: lock mobimux. */
export const lockIcon = () => icon(["M6 11h12v10H6z", "M8.5 11V7.5a3.5 3.5 0 0 1 7 0V11", "M12 15v2.5"]);
/** An open padlock: text size and zoom are unlocked. */
export const unlockIcon = () => icon(["M6 11h12v10H6z", "M8.5 11V7.5a3.5 3.5 0 0 1 6.8-1.2", "M12 15v2.5"]);
/** A microphone: speak a prompt. */
export const micIcon = () => icon(["M12 3a3 3 0 0 0 -3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0 -3 -3z", "M5.5 11a6.5 6.5 0 0 0 13 0", "M12 17.5V21", "M8.5 21h7"]);

/** A paper clip: attach a file. */
export const clipIcon = () =>
  icon(["M20 11.5l-7.6 7.6a5 5 0 0 1 -7.1 -7.1l8.1 -8.1a3.3 3.3 0 0 1 4.7 4.7l-8 8a1.7 1.7 0 0 1 -2.4 -2.4l7.3 -7.3"]);

/** A folder with a tab: a folder. */
export const folderIcon = () => icon(["M3 6.5a1.5 1.5 0 0 1 1.5 -1.5h4.2l2 2.2h8.8a1.5 1.5 0 0 1 1.5 1.5v9.8a1.5 1.5 0 0 1 -1.5 1.5h-15a1.5 1.5 0 0 1 -1.5 -1.5z"]);
const FILE = ["M14 3H7a2 2 0 0 0 -2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2 -2V8z", "M14 3v5h5"];
/** A sheet of paper with a folded corner: a file. */
export const fileIcon = () => icon(FILE);
const FILE_SOLID = "M7 3h7l5 5v11a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z";
/** A solid file with a slot struck through it: follow-ups run on every stop, files changed or not. */
export const anyStopIcon = () =>
  solidIcon([{ d: `${FILE_SOLID} M7.35 5.65L18.35 16.65 16.65 18.35 5.65 7.35z`, evenodd: true }]);

/** A gear: eight teeth around a hole, for settings and menus. */
export const gearIcon = () => {
  const pt = (r: number, deg: number) => {
    const a = (deg * Math.PI) / 180;
    return `${(12 + r * Math.cos(a)).toFixed(2)} ${(12 + r * Math.sin(a)).toFixed(2)}`;
  };
  const rim = Array.from({ length: 8 }, (_, k) => {
    const c = k * 45;
    return `${pt(7.6, c - 15)} L${pt(10.4, c - 9)} L${pt(10.4, c + 9)} L${pt(7.6, c + 15)}`;
  }).join(" L");
  return icon([`M${rim} Z`, "M15 12a3 3 0 1 0 -6 0a3 3 0 1 0 6 0"]);
};

/** A speaker with sound waves: read a reply aloud or phone loudspeaker output. */
export const speakerIcon = () => icon(["M4 9.5h3.5L12 5.5v13l-4.5-4H4z", "M15.5 9a4 4 0 0 1 0 6", "M18 6.5a7.5 7.5 0 0 1 0 11"]);
/** A phone handset: sound played as a call. */
export const handsetIcon = () =>
  icon(["M6.5 4.5h3l1.5 4-2 1.5a11 11 0 0 0 5 5l1.5-2 4 1.5v3a2 2 0 0 1-2.2 2A15.5 15.5 0 0 1 4.5 6.7a2 2 0 0 1 2-2.2z"]);
/** A square: stop. */
export const stopIcon = () => icon(["M7 7h10v10H7z"]);
/** The usual share mark: three dots joined by two lines. */
export const shareIcon = () => icon(["M8.6 10.7l6.8-4M8.6 13.3l6.8 4"], [[18, 5.5, 2.6], [6, 12, 2.6], [18, 18.5, 2.6]]);

/** An aside: a small speech bubble branching off a larger one. */
export const asideIcon = () =>
  icon([
    "M3.5 5.5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2H8.5l-3 2.5v-2.5a2 2 0 0 1-2-2z",
    "M15.5 9.5h3a2 2 0 0 1 2 2v4.5a2 2 0 0 1-2 2v2.5l-3-2.5h-4a2 2 0 0 1-2-2v-1",
  ]);

/** A board on its stand. */
export const boardIcon = () => icon(["M3.5 4.5h17v11h-17z", "M12 15.5v4", "M8 20l4-4.5 4 4.5"]);

/** A tag: labels. */
export const tagIcon = () => icon(["M3 12V4h8l10 10 -8 8z"], [[7.5, 8.5, 1.5]]);

/** A pencil: rename. */
export const pencilIcon = () => icon(["M4 20h4L19 9l-4 -4L4 16z"]);

/** An arrow out into a frame: free a nested shell into its own session. */
export const freeIcon = () => icon(["M4 12h11", "M11 7l5 5-5 5", "M18 4v16"]);

/** A cross: end. */
export const crossIcon = () => icon(["M6 6l12 12M18 6L6 18"]);

/** Three shortening lines and an arrow onward: follow-ups. */
export const followupsIcon = () => icon(["M4 6h16", "M4 12h10", "M4 18h7", "M17 15l3 3-3 3"]);
/** A solid eye with its pupil cut out: reviewers. */
export const reviewIcon = () =>
  solidIcon([
    {
      d: "M2.5 12s3.5-6.5 9.5-6.5 9.5 6.5 9.5 6.5-3.5 6.5-9.5 6.5S2.5 12 2.5 12z M12 9.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 1 0 0-5.6z",
      evenodd: true,
    },
  ]);

/** A solid sparkle and a small plus: AI remediation. */
export const sparkleIcon = () =>
  solidIcon([
    "M10 5l1.8 4.7L16.5 11.5l-4.7 1.8L10 18l-1.8-4.7L3.5 11.5l4.7-1.8z",
    "M17 3h2v2.5h2.5v2H19V10h-2V7.5h-2.5v-2H17z",
  ]);
const BRANCH_SOLID = ["M5 7h2v10H5z", "M17 9c0 4.5-12 2.5-12 8h2c0-4.5 12-2.5 12-8z"];
const BRANCH_NODES: [number, number, number][] = [[6, 5, 2.2], [6, 19, 2.2], [18, 7, 2.2]];
/** Solid lines forking, with solid nodes: git branch. */
export const branchIcon = () => solidIcon(BRANCH_SOLID, BRANCH_NODES);
/** A git branch with a dot above it: the project folder has uncommitted changes. */
export const gitDirtyIcon = () => solidIcon(BRANCH_SOLID, [...BRANCH_NODES, [18, 2, 2]]);
/** A solid box with a plus cut out: git add. */
export const addIcon = () =>
  solidIcon([{ d: "M4.5 4.5h15v15h-15z M11 8h2v3h3v2h-3v3h-2v-3H8v-2h3z", evenodd: true }]);
/** A solid node on a line: git commit. */
export const commitIcon = () =>
  solidIcon(["M3 11h6v2H3z", "M15 11h6v2h-6z", "M12 8.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 1 0 0-7z"]);
/** A solid arrow up to a bar: git push. */
export const pushIcon = () => solidIcon(["M5 3h14v2.5H5z", "M11 9h2v11h-2z", "M12 6.5L5.5 13h13z"]);
/** A solid prompt and cursor: a shell command. */
export const shellIcon = () => solidIcon(["M4 5.5L11 12 4 18.5v-3.4L7.2 12 4 8.9z", "M12 17h8v2.5h-8z"]);

/** A laptop: continue on the computer. */
export const laptopIcon = () => icon(["M5 5h14v10H5z", "M2.5 19h19"]);
/** A power symbol: end the session. */
export const powerIcon = () => icon(["M12 3v8", "M7.5 6.5a7 7 0 1 0 9 0"]);
/** A circular arrow: clear the session and start over. */
export const clearIcon = () => icon(["M4.5 12a7.5 7.5 0 1 0 2.2 -5.3", "M4 4v4h4"]);
/** A plus: start a new one. */
export const plusIcon = () => icon(["M12 5v14M5 12h14"]);
/** A push pin: pin a session to the top of the home page. */
export const pinIcon = () => icon(["M9 3h6l-1 6 4 4H6l4-4z", "M12 13v8"]);

/** A box with a lid: archive a session. */
export const archiveIcon = () => icon(["M3 4h18v4H3z", "M5 8v12h14V8", "M10 12h4"]);
/** A magnifying glass: find in the conversation. */
export const searchIcon = () => icon(["M16.5 10.5a6 6 0 1 1 -12 0a6 6 0 1 1 12 0", "M20 20l-5.2 -5.2"]);
/** Two arrows chasing each other round: reload the agent program. */
export const reloadIcon = () => icon(["M20 4v5h-5", "M4 20v-5h5", "M5.6 9a7 7 0 0 1 11.6 -2.6L20 9", "M4 15l2.8 2.6A7 7 0 0 0 18.4 15"]);
/** A bell: notifications on this device. */
export const bellIcon = () => icon(["M6 16V11a6 6 0 0 1 12 0v5l2 2H4z", "M10 20a2 2 0 0 0 4 0"]);
/** A bell struck through: notifications paused or off on this device. */
export const bellOffIcon = () => icon(["M6 16V11a6 6 0 0 1 12 0v5l2 2H4z", "M10 20a2 2 0 0 0 4 0", "M4 4l16 16"]);
/** A microphone struck through: microphone muted. */
export const micOffIcon = () =>
  icon(["M12 3a3 3 0 0 0 -3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0 -3 -3z", "M5.5 11a6.5 6.5 0 0 0 13 0", "M12 17.5V21", "M8.5 21h7", "M4 4l16 16"]);
/** A speech bubble: open the attached session's chat. */
export const chatIcon = () => icon(["M4 5.5a2 2 0 0 1 2 -2h12a2 2 0 0 1 2 2v9a2 2 0 0 1 -2 2H9l-4.5 3.5v-3.5H6a2 2 0 0 1 -2 -2z"]);
/** A horizontal minimize bar: collapse the Jarvis sheet back down to the floating orb. */
export const minimizeIcon = () => icon(["M5 12h14"]);
/** A terminal frame with prompt chevron and cursor: open the terminal view. */
export const terminalIcon = () => icon(["M4 5.5h16a1.5 1.5 0 0 1 1.5 1.5v10a1.5 1.5 0 0 1 -1.5 1.5H4A1.5 1.5 0 0 1 2.5 17V7A1.5 1.5 0 0 1 4 5.5z", "M7.5 10l2.8 2.2-2.8 2.2", "M12.5 14.4h4"]);
/** Two overlapping sheets: copy to the clipboard. */
export const copyIcon = () =>
  icon([
    "M9 9a1.5 1.5 0 0 1 1.5-1.5h8A1.5 1.5 0 0 1 20 9v10a1.5 1.5 0 0 1-1.5 1.5h-8A1.5 1.5 0 0 1 9 19z",
    "M6 15.5h-.5A1.5 1.5 0 0 1 4 14V5a1.5 1.5 0 0 1 1.5-1.5h9A1.5 1.5 0 0 1 16 5v.5",
  ]);
/** A checkmark: copied confirmation. */
export const checkIcon = () => icon(["M5 13l4.5 4.5L19 7"]);
