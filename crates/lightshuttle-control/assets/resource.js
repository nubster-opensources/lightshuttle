(function () {
  var pane = document.getElementById("log-pane");
  var name = pane.dataset.resource;
  var protocol = location.protocol === "https:" ? "wss:" : "ws:";
  var socket = null;
  var lineBreak = String.fromCharCode(10);
  function note(text) {
    pane.appendChild(document.createTextNode(text));
  }
  function open() {
    if (socket) {
      socket.onclose = null;
      socket.close();
    }
    socket = new WebSocket(protocol + "//" + location.host + "/ws/logs/" + encodeURIComponent(name));
    socket.onmessage = function (event) {
      try {
        var frame = JSON.parse(event.data);
        note((frame.stream === "stderr" ? "[stderr] " : "") + (frame.data || ""));
      } catch (_e) {
        note(event.data);
      }
      pane.scrollTop = pane.scrollHeight;
    };
    socket.onerror = function () {
      note(lineBreak + "[log stream error]" + lineBreak);
    };
    socket.onclose = function () {
      note(lineBreak + "[log stream closed]" + lineBreak);
    };
  }
  pane.textContent = "";
  open();
  // A resource started on demand has no log stream until it runs, and a
  // restart ends the old one: the state block above is swapped by HTMX
  // every two seconds, and the log stream is reopened when the status
  // turns to running, without reloading the page.
  var state = document.getElementById("resource-state");
  function currentStatus() {
    var body = state.querySelector("[data-status]");
    return body ? body.dataset.status : null;
  }
  var lastStatus = currentStatus();
  state.addEventListener("htmx:afterSwap", function () {
    var status = currentStatus();
    if (status !== null && status !== lastStatus && status === "running") {
      pane.textContent = "";
      open();
    }
    lastStatus = status;
  });
})();
