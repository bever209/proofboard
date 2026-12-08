import { useState } from "react";
import { INKS, Whiteboard } from "./Whiteboard";

const ADJ = ["Curious", "Clever", "Bold", "Calm", "Brisk", "Keen", "Witty", "Quiet", "Lucky", "Sly"];
const WHO = ["Noether", "Gauss", "Euler", "Ramanujan", "Hypatia", "Riemann", "Lovelace", "Turing", "Galois", "Germain", "Cantor", "Hilbert", "Mirzakhani", "Fermat", "Abel", "Kovalevskaya"];
const pick = <T,>(a: T[]) => a[Math.floor(Math.random() * a.length)];

function stored(key: string, make: () => string): string {
  try {
    const v = localStorage.getItem(key);
    if (v) return v;
    const n = make();
    localStorage.setItem(key, n);
    return n;
  } catch {
    return make();
  }
}

/** Board id from /b/<id>; anything else gets a fresh board. */
function roomFromUrl(): string {
  const m = location.pathname.match(/^\/b\/([A-Za-z0-9_-]{1,64})$/);
  if (m) return m[1];
  const id = Array.from(crypto.getRandomValues(new Uint8Array(6)), (b) => "abcdefghjkmnpqrstuvwxyz23456789"[b % 31]).join("");
  history.replaceState(null, "", `/b/${id}`);
  return id;
}

export function App() {
  const [room] = useState(roomFromUrl);
  const [name] = useState(() => stored("proofboard.name", () => `${pick(ADJ)} ${pick(WHO)}`));
  const [color] = useState(() => Number(stored("proofboard.color", () => String(pick(INKS.slice(1))))));
  return <Whiteboard room={room} name={name} color={color} />;
}
