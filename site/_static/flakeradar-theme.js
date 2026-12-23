// Dark by default, as in the dashboard; the choice is remembered. Loaded in
// <head> so the theme is set before the first paint.
(function () {
  "use strict";
  var KEY = "flakeradar-theme";
  var root = document.documentElement;

  function store(key, value) {
    try {
      localStorage.setItem(key, value);
    } catch (e) {
      // Storage blocked: the theme still applies to this page.
    }
  }

  function saved() {
    try {
      return localStorage.getItem(KEY);
    } catch (e) {
      return null;
    }
  }

  function apply(theme) {
    root.dataset.theme = theme;
    store("theme", theme); // Furo's own script reads this key.
    if (document.body) document.body.dataset.theme = theme;
    var label = "Switch to " + (theme === "dark" ? "light" : "dark") + " theme";
    document.querySelectorAll("[data-fr-theme]").forEach(function (button) {
      button.setAttribute("aria-label", label);
      button.title = label;
    });
  }

  root.classList.remove("no-js");
  apply(saved() === "light" ? "light" : "dark");

  document.addEventListener("DOMContentLoaded", function () {
    apply(root.dataset.theme);
  });
  // A page restored by the back button keeps its old theme otherwise.
  window.addEventListener("pageshow", function () {
    apply(saved() === "light" ? "light" : "dark");
  });

  document.addEventListener("click", function (event) {
    if (!event.target.closest("[data-fr-theme]")) return;
    var next = root.dataset.theme === "dark" ? "light" : "dark";
    store(KEY, next);
    apply(next);
    document.dispatchEvent(new CustomEvent("fr-theme"));
  });

  // The menu buttons are labels of Furo's checkboxes: make the keyboard work,
  // and let Escape close an open drawer.
  document.addEventListener("keydown", function (event) {
    if (event.key === "Escape") {
      document.querySelectorAll(".sidebar-toggle:checked").forEach(function (box) {
        box.checked = false;
      });
      return;
    }
    var label = event.target.closest("label[role=button]");
    if (label && (event.key === "Enter" || event.key === " ")) {
      event.preventDefault();
      label.click();
    }
  });
})();
