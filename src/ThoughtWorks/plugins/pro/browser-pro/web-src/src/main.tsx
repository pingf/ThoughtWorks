import { createRoot } from "react-dom/client";
import "dishui/css";
import { App } from "./App";
import styles from "./panel.module.css";

const root = document.getElementById("root");
if (root) {
  root.className = styles.root ?? "";
  createRoot(root).render(<App />);
}
