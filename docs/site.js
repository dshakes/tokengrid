// Shared by every page: the theme switch and copy buttons on code.
(function () {
  const root = document.documentElement, saved = localStorage.getItem("tg-theme");
  if (saved) root.dataset.theme = saved;
  const btn = document.getElementById("theme");
  if (btn) btn.onclick = () => {
    const dark = root.dataset.theme ? root.dataset.theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
    root.dataset.theme = dark ? "light" : "dark";
    localStorage.setItem("tg-theme", root.dataset.theme);
  };
  window.addCopy = (scope) => scope.querySelectorAll(".codebox").forEach((box) => {
    if (box.querySelector(".copy")) return;
    const b = document.createElement("button");
    b.className = "copy"; b.type = "button"; b.textContent = "Copy";
    b.onclick = () => navigator.clipboard.writeText(box.querySelector("pre").innerText).then(() => { b.textContent = "Copied"; setTimeout(() => (b.textContent = "Copy"), 1400); });
    box.appendChild(b);
  });
})();
