// neonhive session viewer. Draws the JSON that `neonhive export` embedded in
// the page. Rust computed every number; this script only lays them out.
// Text from the session is only ever set with textContent or as an
// attribute value: the page is built with DOM calls, never from markup.
(function () {
  "use strict";

  var DATA = JSON.parse(document.getElementById("session-data").textContent);
  var agents = Array.isArray(DATA.agents) ? DATA.agents : [];
  var events = Array.isArray(DATA.events) ? DATA.events : [];
  var totals = DATA.totals || {};
  var span = Math.max(0, Number(DATA.span_ms) || 0);

  // Every table that data is looked up in has no prototype, so an id, a
  // status or a kind named like an Object property finds nothing. Events
  // and parents name an agent by its position in `agents`, not by its id.
  function table(o) {
    var t = Object.create(null);
    Object.keys(o).forEach(function (k) { t[k] = o[k]; });
    return t;
  }

  var EVENT_STEP = 400;
  var KIND_WORDS = table({
    spawn: "Started",
    done: "Finished",
    failed: "✕ Failed",
    message: "Message",
    tool: "Tool call",
    error: "✕ Tool error",
    text: "Wrote text",
    prompt: "Prompt"
  });
  var STATUS_WORDS = table({ running: "still running", done: "finished", failed: "failed" });
  var STATUS_ICONS = table({ running: "▶", done: "✓", failed: "✕" });
  var HEALTH_WHY = table({
    looping: "it made the same tool call several times in a row",
    erroring: "several tool calls in a row failed",
    stalled: "it went quiet for a long time while still running"
  });
  var AUDIT_TITLES = table({
    read: "Files read",
    write: "Files written",
    execute: "Commands run",
    network: "Network"
  });
  var MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August",
    "September", "October", "November", "December"];

  var state = { agent: 0, event: -1, filter: "", onlySelected: false, limit: EVENT_STEP, markerT: null };
  var rowButtons = [];
  var tracks = [];
  var markers = [];
  var axisTrack = null;
  var tickNodes = [];
  var narrow = window.matchMedia ? window.matchMedia("(max-width: 900px)") : { matches: false };

  // ------------------------------------------------------------ helpers

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = String(text);
    return e;
  }

  function add(parent) {
    for (var i = 1; i < arguments.length; i++) {
      var k = arguments[i];
      if (k === null || k === undefined || k === false) continue;
      parent.appendChild(typeof k === "object" ? k : document.createTextNode(String(k)));
    }
    return parent;
  }

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function num(n) {
    return Number(n || 0).toLocaleString("en-US");
  }

  function plural(n, one, many) {
    return num(n) + " " + (Number(n) === 1 ? one : many);
  }

  function tokens(n) {
    n = Number(n || 0);
    if (n >= 1e6) return (n / 1e6).toFixed(1) + " million";
    return num(n);
  }

  function usd(u) {
    if (u === null || u === undefined) return null;
    if (u >= 100) return "$" + u.toFixed(0);
    if (u >= 0.01) return "$" + u.toFixed(2);
    if (u > 0) return "less than $0.01";
    return "$0.00";
  }

  // A length of time in words: "4 min 10 s".
  function duration(ms) {
    ms = Math.max(0, Number(ms) || 0);
    if (ms < 1000) return ms === 0 ? "0 s" : (ms / 1000).toFixed(1) + " s";
    var s = Math.round(ms / 1000);
    var h = Math.floor(s / 3600);
    var m = Math.floor((s % 3600) / 60);
    s = s % 60;
    if (h > 0) return h + " h " + m + " min";
    if (m > 0) return m + " min" + (s ? " " + s + " s" : "");
    return s + " s";
  }

  function pad(n) {
    return (n < 10 ? "0" : "") + n;
  }

  // A time since the session start: "1:05", "1:02:05", or "0:12.4" in a
  // short session.
  function clock(ms) {
    ms = Math.max(0, Number(ms) || 0);
    var total = Math.floor(ms / 1000);
    var h = Math.floor(total / 3600);
    var m = Math.floor((total % 3600) / 60);
    var s = total % 60;
    var out = h > 0 ? h + ":" + pad(m) + ":" + pad(s) : m + ":" + pad(s);
    if (span < 300000) out += "." + Math.floor((ms % 1000) / 100);
    return out;
  }

  function pct(t) {
    if (span <= 0) return 0;
    return Math.min(100, Math.max(0, (Number(t) / span) * 100));
  }

  function place(node, from, to) {
    var a = pct(from);
    node.style.left = a + "%";
    if (to !== undefined) node.style.width = Math.max(0, pct(to) - a) + "%";
    return node;
  }

  function agentName(i) {
    var a = typeof i === "number" ? agents[i] : null;
    if (!a) return "unknown agent";
    return a.name || a.type || a.id;
  }

  // The same date and time for every reader: "1 January 2026 at 09:00 UTC".
  function utcStamp(ms) {
    var d = new Date(ms);
    if (isNaN(d.getTime())) return "";
    return d.getUTCDate() + " " + MONTHS[d.getUTCMonth()] + " " + d.getUTCFullYear() +
      " at " + pad(d.getUTCHours()) + ":" + pad(d.getUTCMinutes()) + " UTC";
  }

  // One tab stop for a list of buttons: the one at `at` is in the tab order,
  // the others are reached with the arrow keys.
  function setStop(list, at) {
    list.forEach(function (b, k) { b.setAttribute("tabindex", k === at ? "0" : "-1"); });
  }

  function flagged(a) {
    return a.health && a.health !== "ok";
  }

  // ------------------------------------------------------------ header

  function drawHeader() {
    var title = DATA.title || "Untitled session";
    document.getElementById("title").textContent = title;
    var when = document.getElementById("when");
    if (DATA.start_ms !== null && DATA.start_ms !== undefined) {
      var stamp = utcStamp(DATA.start_ms);
      var text = stamp ? "Started " + stamp : "";
      if (totals.duration_ms !== null && totals.duration_ms !== undefined) {
        text += (text ? ", " : "") + "lasted " + duration(totals.duration_ms);
      }
      when.textContent = text + ".";
    } else {
      when.textContent = "The transcript records no times.";
    }

    var list = document.getElementById("totals");
    function item(strong, rest, cls) {
      var li = el("li", cls || "");
      // A real space between the number and its words, for copy and for
      // screen readers; a colon or comma follows its number directly.
      add(li, el("strong", "", strong), (/^[:,.]/.test(rest) ? "" : " ") + rest);
      list.appendChild(li);
    }
    var n = Number(totals.agents || 0);
    item(num(n), (n === 1 ? "agent" : "agents") +
      (n > 1 ? " (the main agent and " + plural(n - 1, "subagent", "subagents") + ")" : ""));
    item(num(totals.tool_calls), Number(totals.tool_calls) === 1 ? "tool call" : "tool calls");
    item(num(totals.errors), Number(totals.errors) === 1 ? "tool error" : "tool errors",
      totals.errors > 0 ? "bad" : "");
    item(tokens(totals.tokens), "tokens");
    var cost = usd(totals.cost_usd);
    if (cost === null) {
      item("Cost unknown", ": " + plural(totals.unpriced_agents, "agent is", "agents are") +
        " on a model with no known price");
    } else if (totals.cost_lower_bound) {
      item(cost, "estimated cost, at least (" +
        plural(totals.unpriced_agents, "agent", "agents") + " on a model with no known price)");
    } else {
      item(cost, "estimated cost");
    }
    if (totals.duration_ms !== null && totals.duration_ms !== undefined) {
      item(duration(totals.duration_ms), "long");
    }
    if (totals.failed > 0) item(num(totals.failed), totals.failed === 1 ? "agent failed" : "agents failed", "bad");
    if (totals.flagged > 0) {
      item("⚠ " + num(totals.flagged), totals.flagged === 1 ? "agent flagged" : "agents flagged", "warn");
    } else {
      item("No", "agent flagged");
    }
  }

  // ------------------------------------------------------------ legend

  function drawLegend() {
    var ul = el("ul", "legend");
    function entry(swatchCls, words) {
      var li = el("li");
      var sw = el("span", "swatch " + swatchCls);
      sw.setAttribute("aria-hidden", "true");
      add(li, sw, words);
      ul.appendChild(li);
    }
    entry("done", "Finished");
    entry("running", "Still running when the transcript ends (fades out)");
    entry("failed", "Failed (striped, marked ✕)");
    entry("done flagged", "Flagged as looping, erroring or stalled (outlined, marked ⚠)");
    entry("pause-swatch", "Paused: finished, then resumed later");
    entry("quiet-swatch", "Quiet: nothing happened for 5 minutes or more");
    entry("marker-swatch", "Time of the selected event");
    var box = document.getElementById("legend");
    clear(box);
    box.appendChild(ul);
  }

  // ------------------------------------------------------------ chart

  // About six ticks at a round step.
  function ticks() {
    var steps = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 21600, 43200, 86400];
    var step = steps[steps.length - 1] * 1000;
    for (var i = 0; i < steps.length; i++) {
      if (span / (steps[i] * 1000) <= 7) { step = steps[i] * 1000; break; }
    }
    while (span / step > 7) step *= 2;
    var out = [];
    for (var t = 0; t <= span && out.length < 64; t += step) out.push(t);
    return out;
  }

  function tickLabel(t) {
    var s = Math.round(t / 1000);
    var h = Math.floor(s / 3600);
    var m = Math.floor((s % 3600) / 60);
    s = s % 60;
    return h > 0 ? h + ":" + pad(m) + ":" + pad(s) : m + ":" + pad(s);
  }

  function drawChart() {
    var chart = document.getElementById("chart");
    clear(chart);
    rowButtons = [];
    tracks = [];
    var quiet = Array.isArray(DATA.quiet) ? DATA.quiet : [];
    var marks = ticks();

    var axis = el("div", "axis-row");
    axis.setAttribute("aria-hidden", "true");
    var axisName = el("div", "cell-name", "Agent · time since start");
    axisTrack = el("div", "track");
    tickNodes = [];
    marks.forEach(function (t, i) {
      var tick = place(el("span", "tick", tickLabel(t)), t);
      tick.setAttribute("data-t", String(t));
      if (i > 0 && pct(t) > 92) tick.className = "tick end";
      axisTrack.appendChild(tick);
      tickNodes.push(tick);
    });
    add(axis, axisName, axisTrack);
    chart.appendChild(axis);
    tracks.push(axisTrack);

    agents.forEach(function (a, i) {
      var row = el("button", "row");
      row.type = "button";
      row.setAttribute("aria-pressed", "false");
      var name = el("span", "cell-name");
      name.style.paddingLeft = (0.6 + Math.min(Number(a.depth) || 0, 12) * 1.1) + "rem";
      var line = el("span", "name-line");
      if (a.depth > 0) {
        var tree = el("span", "tree", "↳");
        tree.setAttribute("aria-hidden", "true");
        line.appendChild(tree);
      }
      var full = el("span", "agent-name", agentName(i));
      full.setAttribute("title", agentName(i));
      add(line, full);
      name.appendChild(line);
      var status = el("span", "badge " + a.status,
        (STATUS_ICONS[a.status] || "") + " " + (STATUS_WORDS[a.status] || a.status));
      name.appendChild(status);
      if (flagged(a)) name.appendChild(el("span", "badge flag", "⚠ " + a.health));

      var track = el("span", "track");
      track.setAttribute("aria-hidden", "true");
      marks.forEach(function (t) {
        if (t > 0) track.appendChild(place(el("span", "gridline"), t));
      });
      quiet.forEach(function (q) {
        track.appendChild(place(el("span", "quiet"), q[0], q[1]));
      });
      var runs = Array.isArray(a.runs) ? a.runs : [];
      runs.forEach(function (r, k) {
        if (k > 0) track.appendChild(place(el("span", "pause"), runs[k - 1][1], r[0]));
        var bar = place(el("span", "bar " + a.status + (flagged(a) ? " flagged" : "")), r[0], r[1]);
        bar.setAttribute("title", agentName(i) + ": ran from " + clock(r[0]) + " to " + clock(r[1]) +
          " (" + duration(r[1] - r[0]) + ")");
        track.appendChild(bar);
      });
      // Drawn at the end of the last bar; the track's right margin leaves
      // room for it at the edge of the chart.
      var endText = (a.status === "failed" ? "✕" : "") + (flagged(a) ? "⚠" : "");
      if (endText && runs.length) {
        var end = runs[runs.length - 1][1];
        track.appendChild(place(el("span", "end-mark " + (a.status === "failed" ? "failed" : "flag"), endText), end));
      }
      add(row, name, track);
      row.addEventListener("click", function () { selectAgent(i, true); });
      row.addEventListener("keydown", function (e) { moveFocus(e, rowButtons, i); });
      row.addEventListener("focus", function () { setStop(rowButtons, i); });
      chart.appendChild(row);
      rowButtons.push(row);
      tracks.push(track);
    });
    setStop(rowButtons, state.agent);
    layoutTicks();
    drawMarker(state.markerT);
    var count = document.getElementById("chart-count");
    count.textContent = agents.length === 1 ? "Showing the 1 agent of this session." :
      "Showing all " + num(agents.length) + " agents. The chart scrolls when they do not all fit.";
  }

  // Hides a tick label that would overlap the one before it or run past the
  // end of the axis. The first tick stays.
  function layoutTicks() {
    if (!axisTrack) return;
    var width = axisTrack.clientWidth;
    var edge = -Infinity;
    tickNodes.forEach(function (tick, i) {
      tick.style.visibility = "visible";
      var w = tick.offsetWidth;
      var x = (pct(Number(tick.getAttribute("data-t"))) / 100) * width;
      var from = tick.className.indexOf("end") >= 0 ? x - w : x;
      if (i > 0 && (from < edge + 6 || from + w > width + 1)) {
        tick.style.visibility = "hidden";
      } else {
        edge = from + w;
      }
    });
  }

  // Arrow keys, Home and End move between the buttons of a list.
  function moveFocus(e, list, i) {
    var to = -1;
    if (e.key === "ArrowDown") to = i + 1;
    else if (e.key === "ArrowUp") to = i - 1;
    else if (e.key === "Home") to = 0;
    else if (e.key === "End") to = list.length - 1;
    else return;
    e.preventDefault();
    to = Math.max(0, Math.min(list.length - 1, to));
    if (list[to]) {
      setStop(list, to);
      list[to].focus();
    }
  }

  // The marker for time `t` on every row, and its label below the ticks,
  // kept inside the axis.
  function drawMarker(t) {
    markers.forEach(function (m) { if (m.parentNode) m.parentNode.removeChild(m); });
    markers = [];
    state.markerT = t === undefined ? null : t;
    if (t === null || t === undefined) return;
    tracks.forEach(function (track, k) {
      var m = place(el("span", "marker"), t);
      track.appendChild(m);
      markers.push(m);
      if (k === 0) {
        var label = place(el("span", "marker-label", clock(t)), t);
        track.appendChild(label);
        markers.push(label);
        var width = track.clientWidth;
        var w = label.offsetWidth;
        var x = (pct(t) / 100) * width - w / 2;
        label.style.left = Math.max(0, Math.min(width - w, x)) + "px";
      }
    });
  }

  // ------------------------------------------------------------ events

  var searchText = events.map(function (e) {
    return (agentName(e.a) + " " + (KIND_WORDS[e.k] || e.k) + " " + (e.l || "")).toLowerCase();
  });

  // The kind of an event, the detail it carries, and whose it is: each fact
  // once.
  function drawEvents(focusAt) {
    var list = document.getElementById("events");
    clear(list);
    var q = state.filter.trim().toLowerCase();
    var only = state.onlySelected ? state.agent : null;
    var shown = 0;
    var matched = 0;
    var buttons = [];
    var firstNew = -1;
    for (var i = 0; i < events.length; i++) {
      var e = events[i];
      if (only !== null && e.a !== only) continue;
      if (q && searchText[i].indexOf(q) < 0) continue;
      matched++;
      if (shown >= state.limit) continue;
      if (shown === focusAt) firstNew = buttons.length;
      shown++;
      buttons.push(eventItem(list, e, i, buttons));
    }
    var current = -1;
    buttons.forEach(function (b, k) { if (b.getAttribute("aria-current") === "true") current = k; });
    setStop(buttons, current >= 0 ? current : 0);
    var count = document.getElementById("event-count");
    if (events.length === 0) {
      count.textContent = "The transcript has no events to list.";
    } else if (matched === 0) {
      count.textContent = "No event matches. " + plural(events.length, "event", "events") + " in all.";
    } else if (matched > shown) {
      count.textContent = "Showing the first " + num(shown) + " of " + plural(matched, "matching event", "matching events") +
        " (" + num(events.length) + " in all).";
    } else if (matched < events.length) {
      count.textContent = "Showing " + plural(matched, "event", "events") + " of " + num(events.length) + ".";
    } else {
      count.textContent = "Showing all " + plural(matched, "event", "events") + ".";
    }
    var more = document.getElementById("more");
    var moreBox = document.getElementById("more-box");
    if (matched > shown) {
      var next = Math.min(EVENT_STEP, matched - shown);
      more.textContent = "Show " + num(next) + " more events (" + num(matched - shown) + " not shown)";
      moreBox.hidden = false;
    } else {
      moreBox.hidden = true;
    }
    if (firstNew >= 0 && buttons[firstNew]) {
      setStop(buttons, firstNew);
      buttons[firstNew].focus();
    }
  }

  function eventItem(list, e, i, buttons) {
    var li = el("li");
    var b = el("button", "event");
    b.type = "button";
    if (i === state.event) b.setAttribute("aria-current", "true");
    var detail = el("span", "what");
    if (e.l) add(detail, e.l, " ");
    add(detail, el("span", "who", (e.l ? "· " : "") + agentName(e.a)));
    add(b, el("span", "time", clock(e.t)), el("span", "kind " + e.k, KIND_WORDS[e.k] || e.k), detail);
    var at = buttons.length;
    b.addEventListener("click", function () {
      state.event = i;
      var current = list.querySelectorAll("[aria-current]");
      for (var k = 0; k < current.length; k++) current[k].removeAttribute("aria-current");
      b.setAttribute("aria-current", "true");
      // Redraws the list when it shows only the selected agent; the button
      // that had the focus is then a new one, so the focus is put back.
      selectAgent(e.a, true);
      drawMarker(e.t);
      var now = list.querySelector("[aria-current]");
      if (now && document.activeElement !== now) now.focus({ preventScroll: true });
    });
    b.addEventListener("keydown", function (ev) { moveFocus(ev, buttons, at); });
    b.addEventListener("focus", function () { setStop(buttons, at); });
    li.appendChild(b);
    list.appendChild(li);
    return b;
  }

  // ------------------------------------------------------------ inspector

  function fact(dl, term, value) {
    var dd = el("dd");
    add(dd, value);
    add(dl, el("dt", "", term), dd);
  }

  function agentLink(i) {
    var b = el("button", "link", agentName(i));
    b.type = "button";
    b.addEventListener("click", function () {
      selectAgent(i, true);
      if (rowButtons[i]) rowButtons[i].focus({ preventScroll: true });
    });
    return b;
  }

  function drawInspector() {
    var box = document.getElementById("inspector");
    clear(box);
    var i = state.agent;
    var a = agents[i];
    if (!a) {
      box.appendChild(el("p", "muted", "No agent selected."));
      return;
    }
    box.appendChild(el("h3", "", agentName(i)));
    var sub = el("p", "muted");
    if (a.parent === null || a.parent === undefined) {
      add(sub, "The main agent of the session (" + a.type + ").");
    } else {
      add(sub, "Started by ", agents[a.parent] ? agentLink(a.parent) : "an unknown agent", ". Type: " + a.type + ".");
    }
    box.appendChild(sub);

    if (a.status === "failed") {
      box.appendChild(el("div", "fail-box", "✕ This agent failed."));
    }
    if (flagged(a)) {
      var f = el("div", "flag-box");
      add(f, el("strong", "", "⚠ Flagged as " + a.health + ": "),
        (HEALTH_WHY[a.health] || "") + (a.reason ? " (" + a.reason + ")." : "."));
      box.appendChild(f);
    }

    var dl = el("dl", "facts");
    fact(dl, "Status", (STATUS_ICONS[a.status] || "") + " " + (STATUS_WORDS[a.status] || a.status) +
      (flagged(a) || a.status === "failed" ? "" : ", not flagged"));
    var runs = Array.isArray(a.runs) ? a.runs : [];
    if (runs.length) {
      var ran = runs.reduce(function (n, r) { return n + Math.max(0, r[1] - r[0]); }, 0);
      fact(dl, "Ran", "from " + clock(runs[0][0]) + " to " + clock(runs[runs.length - 1][1]) +
        " after the start, " + duration(ran) + " in all");
      if (runs.length > 1) {
        fact(dl, "Paused", plural(runs.length - 1, "time", "times") + ": it finished and was resumed later" +
          (a.dropped_pauses > 0 ? " (" + num(a.dropped_pauses) + " shorter pauses not shown)" : ""));
      }
    }
    var cost = usd(a.cost_usd);
    fact(dl, "Estimated cost", cost === null ? "unknown: no price for its model" : cost);
    var t = a.tokens || {};
    fact(dl, "Tokens", tokens(t.total) + " (input " + tokens(t.input) + ", output " + tokens(t.output) +
      ", cache write " + tokens(t.cache_write) + "; cache reads, not counted: " + tokens(t.cache_read) + ")");
    if (Array.isArray(a.models) && a.models.length) fact(dl, a.models.length === 1 ? "Model" : "Models", a.models.join(", "));
    fact(dl, "Tool calls", num(a.tool_calls));
    fact(dl, "Tool errors", num(a.errors));
    var kids = [];
    agents.forEach(function (c, k) { if (k !== i && c.parent === i) kids.push(k); });
    if (kids.length) {
      var ul = el("ul", "plain-list");
      kids.forEach(function (k) { ul.appendChild(add(el("li"), agentLink(k))); });
      fact(dl, "Agents it started", ul);
    }
    box.appendChild(dl);

    box.appendChild(el("h3", "", "Tools used"));
    if (Array.isArray(a.tools) && a.tools.length) {
      var tl = el("ul", "plain-list");
      a.tools.forEach(function (pair) {
        tl.appendChild(add(el("li"), el("code", "", pair[0]), " × " + num(pair[1])));
      });
      box.appendChild(tl);
    } else {
      box.appendChild(el("p", "muted", "No tool calls."));
    }

    if (DATA.audit && a.audit) drawAudit(box, a.audit);
  }

  function drawAudit(box, audit) {
    box.appendChild(el("h3", "", "Audit trail"));
    var calls = audit.calls || {};
    var entries = Array.isArray(audit.entries) ? audit.entries : [];
    var any = ["read", "write", "execute", "network", "other"].some(function (k) { return calls[k] > 0; });
    if (!any) {
      box.appendChild(el("p", "muted", "No tool calls recorded."));
      return;
    }
    box.appendChild(el("p", "note muted",
      "Commands, paths and web addresses as the agent issued them, each cut to 160 characters. " +
      "A command can contain a secret: read this before you share the file."));
    ["read", "write", "execute", "network"].forEach(function (kind) {
      var mine = entries.filter(function (e) { return e.kind === kind; });
      if (!(calls[kind] > 0) && mine.length === 0) return;
      var p = el("p");
      add(p, el("strong", "", AUDIT_TITLES[kind]), " (" + plural(calls[kind] || 0, "call", "calls") +
        (mine.length === 0 ? ", none kept" : "") + ")");
      box.appendChild(p);
      if (mine.length) {
        var ul = el("ul", "plain-list");
        mine.forEach(function (e) {
          ul.appendChild(add(el("li"), el("code", "", e.target), e.count > 1 ? " (" + num(e.count) + " times)" : ""));
        });
        box.appendChild(ul);
      }
    });
    if (calls.other > 0) {
      box.appendChild(el("p", "muted", plural(calls.other, "tool call", "tool calls") +
        " not classified (MCP and unknown tools)."));
    }
    if (audit.dropped > 0) {
      box.appendChild(el("p", "muted", plural(audit.dropped, "entry", "entries") +
        " not kept (each kind keeps the 50 most recent, and one tool call lists at most 16 targets)."));
    }
  }

  // ------------------------------------------------------------ selection

  // Scrolls the chart, not the page, so the row of `i` is in view below the
  // sticky axis.
  function revealRow(i) {
    var chart = document.getElementById("chart");
    var row = rowButtons[i];
    if (!row) return;
    var head = tracks.length ? axisTrack.parentNode.offsetHeight : 0;
    var top = row.offsetTop - head;
    var bottom = row.offsetTop + row.offsetHeight;
    if (top < chart.scrollTop) chart.scrollTop = Math.max(0, top);
    else if (bottom > chart.scrollTop + chart.clientHeight) chart.scrollTop = bottom - chart.clientHeight;
  }

  // `user` is true for a choice the reader made: the row is brought into view
  // in the chart and, in a narrow window where the details sit below the
  // chart, the details are brought into view too.
  function selectAgent(i, user) {
    if (typeof i !== "number" || !agents[i]) return;
    state.agent = i;
    rowButtons.forEach(function (b, k) { b.setAttribute("aria-pressed", k === i ? "true" : "false"); });
    setStop(rowButtons, i);
    drawInspector();
    if (user) {
      revealRow(i);
      if (narrow.matches) {
        var box = document.getElementById("inspector-section");
        if (box.scrollIntoView) box.scrollIntoView({ block: "nearest" });
      }
    }
    if (state.onlySelected) {
      state.limit = EVENT_STEP;
      drawEvents();
    }
  }

  function drawFooter() {
    var f = document.getElementById("about");
    var text = "Made with neonhive export. This file holds the session title, agent names and types, " +
      "tool names, times, token counts and estimated costs. It holds no prompts, no messages between agents, " +
      "no agent output and no tool results.";
    if (DATA.audit) {
      text += " It does hold the audit trail (commands run, paths read and written, web addresses and " +
        "web searches), which can contain secrets or private paths: read it before you share this file.";
    } else {
      text += " Names can still mention files or tasks, so look before you share it.";
    }
    text += " It loads nothing from the network. Costs are estimates from token counts and a built-in price table.";
    f.textContent = text;
  }

  // ------------------------------------------------------------ start

  drawHeader();
  drawLegend();
  drawChart();
  drawFooter();
  var filter = document.getElementById("filter");
  filter.addEventListener("input", function () {
    state.filter = filter.value;
    state.limit = EVENT_STEP;
    drawEvents();
  });
  var only = document.getElementById("only-selected");
  only.addEventListener("change", function () {
    state.onlySelected = only.checked;
    state.limit = EVENT_STEP;
    drawEvents();
  });
  document.getElementById("more").addEventListener("click", function () {
    var before = state.limit;
    state.limit += EVENT_STEP;
    drawEvents(before);
  });
  var pending = 0;
  window.addEventListener("resize", function () {
    if (pending) return;
    pending = window.requestAnimationFrame(function () {
      pending = 0;
      layoutTicks();
      drawMarker(state.markerT);
    });
  });
  selectAgent(0, false);
  drawEvents();
})();
