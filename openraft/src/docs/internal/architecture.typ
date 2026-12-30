// Regenerate with Typst 0.15.1 from this directory:
// typst compile --ignore-system-fonts architecture.typ architecture.svg
#set page(width: 740pt, height: 482pt, margin: 0pt, fill: rgb("#f5f7fb"))

#let ink = rgb("#182845")
#let muted = rgb("#485974")
#let border = rgb("#c7d2e4")
#let request = rgb("#315da5")
#let reply = rgb("#795081")
#let durable = rgb("#2a6953")
#let prose = "New Computer Modern"
#let mono = "DejaVu Sans Mono"

#let at(x, y, body) = place(top + left, dx: x * 1pt, dy: y * 1pt, body)
#let panel(x, y, w, h, fill: white, edge: border, radius: 9pt) = at(
  x, y, rect(width: w * 1pt, height: h * 1pt, radius: radius, fill: fill, stroke: 1pt + edge),
)
#let label-at(x, y, body, size: 13pt, color: ink, weight: "regular", font: prose) = at(
  x, y, text(body, size: size, fill: color, weight: weight, font: font),
)

#let arrow(x, from, to, returning: false) = {
  let color = if returning { reply } else { request }
  let stroke = (paint: color, thickness: 1.35pt, dash: if returning { "dashed" } else { "solid" })
  let down = from < to
  let start = if down { from } else { to + 6 }
  let end = if down { to - 6 } else { from }
  at(x, start, line(end: (0pt, (end - start) * 1pt), stroke: stroke))
  let points = if down { ((0pt, 0pt), (8pt, 0pt), (4pt, 6pt)) }
               else { ((0pt, 6pt), (8pt, 6pt), (4pt, 0pt)) }
  at(x - 4, if down { to - 6 } else { to }, polygon(..points, fill: color))
}

#let handoff(left, right, down, up) = {
  arrow(left, 200, 270)
  arrow(right, 270, 200, returning: true)
  label-at(left + 12, 218, down, size: 11.5pt, color: request)
  label-at(left + 12, 239, up, size: 11.5pt, color: reply)
}

// The node boundary separates the application and network from the Raft tasks.
#panel(20, 87, 700, 318, edge: border, radius: 14pt)
#label-at(42, 99, [ONE RAFT NODE], size: 10.5pt, color: muted, weight: "bold", font: mono)
#panel(202, 12, 336, 35)
#at(202, 22, box(width: 336pt, align(center, text([Application or inbound RPC handler], font: prose, size: 15pt, fill: ink, weight: "bold"))))
#arrow(370, 47, 123)
#label-at(382, 60, [Raft API / snapshot channels], size: 12pt, color: request)

#panel(41, 124, 658, 76, fill: rgb("#eaf1ff"), edge: rgb("#8aa8d8"))
#label-at(58, 135, [RaftCore task], size: 12.5pt, weight: "bold", color: request, font: mono)
#label-at(58, 158, [Engine], size: 16pt, weight: "bold")
#label-at(58, 178, [Updates Raft state without I/O], size: 11.5pt, color: muted)
#at(278, 169, line(end: (114pt, 0pt), stroke: 1.35pt + request))
#at(391, 165, polygon((0pt, 0pt), (7pt, 4pt), (0pt, 8pt), fill: request))
#label-at(286, 151, [Command], size: 11.5pt, color: request, font: mono)
#label-at(425, 158, [Command execution], size: 16pt, weight: "bold")
#label-at(425, 178, [Runs I/O and handles completions], size: 11.5pt, color: muted)

#handoff(57, 211, [Log writes], [I/O completion watch])
#handoff(256, 447, [Apply / install commands], [Completion notifications])
#handoff(486, 682, [Plans, watches, and spawn], [Progress notifications])

#panel(41, 270, 188, 116, fill: rgb("#f1f8f4"), edge: rgb("#a9c9bb"))
#label-at(55, 282, [Log store], size: 16pt, weight: "bold")
#label-at(55, 303, [RaftLogStorage], size: 10.5pt, font: mono, color: muted)
#label-at(55, 326, [Votes, log entries, and optional], size: 11.5pt)
#label-at(55, 342, [committed position], size: 11.5pt)
#label-at(55, 365, [DURABLE], size: 10pt, weight: "bold", font: mono, color: durable)

#panel(241, 270, 220, 116, fill: rgb("#f5f8ff"))
#label-at(255, 282, [State-machine worker], size: 16pt, weight: "bold")
#label-at(255, 303, [RaftStateMachine], size: 10.5pt, font: mono, color: muted)
#label-at(255, 326, [Applies logs and installs snapshots], size: 11.5pt)
#panel(254, 349, 193, 25, fill: rgb("#e5f2e9"), edge: rgb("#c3dbcf"), radius: 5pt)
#label-at(263, 355, [Durable state or snapshot], size: 10.5pt, color: durable, weight: "bold")

#panel(473, 270, 226, 116, fill: rgb("#f6f2fa"), edge: rgb("#d1bfdf"))
#label-at(487, 282, [Leader workers], size: 16pt, weight: "bold")
#label-at(487, 307, [ReplicationCore], size: 10.5pt, font: mono)
#label-at(487, 328, [HeartbeatWorker], size: 10.5pt, font: mono)
#label-at(487, 349, [SnapshotTransmitter], size: 10.5pt, font: mono)
#label-at(624, 307, [Log stream], size: 11.5pt, color: muted)
#label-at(624, 328, [Heartbeats], size: 11.5pt, color: muted)
#label-at(624, 349, [Snapshot], size: 11.5pt, color: muted)
#arrow(587, 386, 433)
#label-at(599, 411, [Raft RPCs], size: 11.5pt, color: request)
#panel(473, 433, 226, 35)
#at(473, 443, box(width: 226pt, align(center, text([Peer node], font: prose, size: 15pt, fill: ink, weight: "bold"))))

#at(42, 439, line(end: (20pt, 0pt), stroke: 1.35pt + request))
#label-at(71, 432, [Requests, calls, and dispatch], size: 11.5pt, color: muted)
#at(42, 458, line(end: (20pt, 0pt), stroke: (paint: reply, thickness: 1.35pt, dash: "dashed")))
#label-at(71, 451, [Completions and progress back to RaftCore], size: 11.5pt, color: muted)
