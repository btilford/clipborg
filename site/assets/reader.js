// Comic reader. Pages and panel rectangles come from comic/pages.json (rects are 0-1 fractions).
(function () {
  var ACTS = { act1: "Act I", act2: "Act II" };
  var ALT = {
    "act1-p01.jpg": "Act I, page 1: a dark night sea, then four men aboard a yacht under a full moon trading boasts about early mornings.",
    "act1-p02.jpg": "Act I, page 2: the men argue at a dinner table about a rebrand, a livestream poll and a launch, while one stands shouting about burpees.",
    "act1-p03.jpg": "Act I, page 3: a heated argument about naming a date, and an open briefcase glowing cyan with a label reading \"weights\".",
    "act1-p04.jpg": "Act I, page 4: a small glowing robot appears at the table and offers help; one man shouts that he doesn't need it.",
    "act1-p05.jpg": "Act I, page 5: a burst of red splatter across the yacht deck, then ripples spreading in dark water under the moon.",
    "act2-p01.jpg": "Act II, page 1: a ruined desert under a glowing triangle; below, an old man in a control room tells an armored, masked man they can fix the memory.",
    "act2-p02.jpg": "Act II, page 2: in a machine workshop a penguin in an apron explains that the clipboard tap listens without polling.",
    "act2-p03.jpg": "Act II, page 3: a close-up of a smiling hooded man with a steel clip plate over his eyes; below, the penguin and the armored man talk beside a table.",
    "act2-p04.jpg": "Act II, page 4: a giant squid-like machine in a red desert offers a shopping list while small robots march toward a glowing cube.",
    "act2-p05.jpg": "Act II, page 5: the armored man faces a giant crab in a green-lit bunker; below, a man riding the crab fights a tentacled creature.",
    "act2-p06.jpg": "Act II, page 6: the armored man stands on a defeated creature beside the crab; a terminal below shows the install commands."
  };
  var root = document.getElementById("reader");
  if (!root) return;
  var PAGES = [], p = 0, k = -1, panelMode = false;
  var img = document.getElementById("img"), where = document.getElementById("where");
  var dots = document.getElementById("dots"), dotEls = [];
  var stage = document.getElementById("stage");

  function pageInAct(i) { var n = 1; for (var j = i - 1; j >= 0 && PAGES[j].act === PAGES[i].act; j--) n++; return n; }
  function preload(i) { if (PAGES[i]) { var x = new Image(); x.src = "comic/" + PAGES[i].src; } }
  function fromHash() { var m = /^#p(\d+)$/.exec(location.hash); if (m) { var n = +m[1] - 1; if (n >= 0 && n < PAGES.length) p = n; } }

  function zoom() {
    var pg = PAGES[p];
    if (k < 0 || !panelMode) { img.style.transform = "none"; return; }
    var r = pg.panels[k], pad = 0.015;
    var x = Math.max(0, r.x - pad), y = Math.max(0, r.y - pad);
    var w = Math.min(1 - x, r.w + 2 * pad), h = Math.min(1 - y, r.h + 2 * pad);
    var s = Math.min(1 / w, 1 / h), cx = x + w / 2, cy = y + h / 2;
    img.style.transform = "translate(" + (0.5 - cx * s) * 100 + "%," + (0.5 - cy * s) * 100 + "%) scale(" + s + ")";
  }
  function render(changedPage) {
    var pg = PAGES[p];
    if (changedPage) {
      img.classList.add("fade");
      img.onload = function () { img.classList.remove("fade"); };
      img.src = "comic/" + pg.src;
      img.alt = ALT[pg.src] || (ACTS[pg.act] + ", page " + pageInAct(p));
      preload(p + 1); preload(p - 1);
      try { history.replaceState(null, "", "#p" + (p + 1)); } catch (e) {}
    }
    zoom();
    var inAct = PAGES.filter(function (x) { return x.act === pg.act; }).length;
    where.textContent = ACTS[pg.act] + " · page " + pageInAct(p) + " of " + inAct +
      (panelMode && k >= 0 ? " · panel " + (k + 1) + "/" + pg.panels.length : "");
    dotEls.forEach(function (d, i) { d.classList.toggle("on", i === p); });
    document.getElementById("prev").disabled = (p === 0 && k <= 0);
    document.getElementById("next").disabled = (p === PAGES.length - 1 && (!panelMode || k === PAGES[p].panels.length - 1));
  }
  function next() {
    if (panelMode && k < PAGES[p].panels.length - 1) { k++; render(false); return; }
    if (p < PAGES.length - 1) { p++; k = panelMode ? 0 : -1; render(true); }
  }
  function prev() {
    if (panelMode && k > 0) { k--; render(false); return; }
    if (p > 0) { p--; k = panelMode ? PAGES[p].panels.length - 1 : -1; render(true); }
  }
  function start() {
    PAGES.forEach(function (pg, i) {
      if (i && pg.act !== PAGES[i - 1].act) { var s = document.createElement("i"); s.className = "act"; dots.appendChild(s); }
      var d = document.createElement("i"); dots.appendChild(d); dotEls.push(d);
    });
    document.getElementById("next").onclick = next; document.getElementById("prev").onclick = prev;
    document.getElementById("hitNext").onclick = next; document.getElementById("hitPrev").onclick = prev;
    document.getElementById("mode").onclick = function (e) {
      panelMode = !panelMode; e.currentTarget.setAttribute("aria-pressed", panelMode);
      k = panelMode ? 0 : -1; render(false);
    };
    addEventListener("keydown", function (e) {
      if (e.altKey || e.ctrlKey || e.metaKey) return;
      if (e.key === "ArrowRight" || e.key === "PageDown") { e.preventDefault(); next(); }
      else if (e.key === "ArrowLeft" || e.key === "PageUp") { e.preventDefault(); prev(); }
      else if (e.key === "Home") { p = 0; k = panelMode ? 0 : -1; render(true); }
      else if (e.key === "End") { p = PAGES.length - 1; k = panelMode ? 0 : -1; render(true); }
    });
    var sx = null, sy = null;
    stage.addEventListener("touchstart", function (e) { sx = e.touches[0].clientX; sy = e.touches[0].clientY; }, { passive: true });
    stage.addEventListener("touchend", function (e) {
      if (sx === null) return;
      var dx = e.changedTouches[0].clientX - sx, dy = e.changedTouches[0].clientY - sy;
      if (Math.abs(dx) > 40 && Math.abs(dx) > Math.abs(dy)) (dx < 0 ? next : prev)();
      sx = null;
    }, { passive: true });
    addEventListener("hashchange", function () { fromHash(); k = panelMode ? 0 : -1; render(true); });
    fromHash(); render(true);
  }
  fetch("comic/pages.json").then(function (r) { return r.json(); }).then(function (d) { PAGES = d; start(); })
    .catch(function () { where.textContent = "The comic could not be loaded."; });
})();
