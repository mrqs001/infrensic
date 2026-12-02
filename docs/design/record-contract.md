# The record contract

`infr-model::v2` defines the evidence an agent sends. `infr-resolve` defines what a reader can conclude from that evidence at a given time.

**What is stored is evidence, and evidence has to be right the first time.** Which process, which socket, which container file, seen in which scan, and whether that scan could see. That cannot be repaired afterwards.

**What is concluded from it is a rule, and rules can be wrong and replaced.** Which processes are one workload, who owns a listening socket, which service a connection reached, which two records are the two ends of one connection. These are computed from the evidence by a resolver whose rules have a version. A wrong rule is fixed and the map is computed again, for every past moment, from the same evidence.

The agent records observations and their sources. The resolver assigns names and groups.

## What it has to make possible

One question, with two times and a rule version:

> `graph(V, K, R)`: what ran on these hosts at time V and what was connected to what, using only what the server had stored by K, as concluded by rule version R.

- V is valid time, on the hosts' clocks. Workloads are those running at V. An edge is drawn for a connection that was open at some moment in a window before V, five minutes by default, because most connections are over in milliseconds and an instant would show almost none. An edge counts two things apart: connections known to have been open in the window, and connections that may have been, last confirmed before it and not known to have ended until later.
- K is knowledge: a position in the server's own ordered log of stored records. Asking again with the same K gives the same answer, whatever arrives later. A wall-clock time maps to a K.
- R is the resolver's rule version. The same V and K under a newer R may give a better answer. The answer carries the version of the rules that made it and the settings they ran with, so a saved answer can be made again.

Every part of an answer says how sure it is: **exact**, **bounded** between two times, **inferred** by a named rule, or **unknown** with the reason. And for every capability it says whether the agent could see at V. A host that reported nothing and a host that was not being watched are different facts.

## What is stored: evidence

### The envelope

Every record carries:

| Field | Meaning |
|---|---|
| `producer` | The enrolled agent installation. Issued at enrolment, kept in the agent's state directory. Not the machine ID. |
| `epoch` | One run of the agent: a random 128-bit value chosen at start. |
| `seq` | A counter from zero within the epoch, across every kind of record. |
| `boot_id` | The kernel's boot ID. |
| `boot_ns` | Time since boot, from the clock that keeps counting through suspend. |
| `wall_ns` | UTC at that moment. |

Two clocks, because the wall clock can step backwards and the boot clock cannot. Order within a boot is by `boot_ns`. The pair gives the mapping to UTC and shows a step when one happens.

The server adds, when it stores a record: the tenant and enrolled host, taken from the authenticated session and never from the record, and the record's position in its log, which is K. The resolver is given one tenant's records. It cannot check that, because a record does not say whose it is. Keeping tenants apart is the store's job.

The machine ID and hostname are facts the producer reports about itself at the start of each epoch. A cloned disk has the same machine ID as its original and a different enrolment. A machine whose ID is regenerated keeps its enrolment and its history.

### Scans

Much of what the agent knows comes from reading `/proc` and a few directories every few seconds. A scan is a record of its own:

- an ID, counting within the epoch
- when it started and ended
- the sequence number of the first record written for it
- for each **scope** it covers, whether it was **complete**

A scope names what was looked at: the process list, the open files of every process, the socket table of one network namespace, which is its listening and its connected sockets read in one pass, one metadata store by its path, the socket unit files. Each has its own verdict, with a reason when it is not complete: the listing failed, some entries were denied, a budget ran out, the source is not on this host.

A container store that is no longer on the host has no descriptions, and the scan says so as a complete look at nothing. A store that is there and cannot be opened is not that: it is an incomplete scope.

A network namespace is read through a process that is in it. When no process is left in one, its socket table cannot be read, and the scan gives no verdict for it. A listening socket there is reported gone only under another scope, the open files of every process: when every process was listed, every one's files were read, and none holds the socket. A process in another namespace can hold it, and then it is not gone.

This is what makes absence usable. "Process 7312 was not in scan 12" means something only if scan 12 listed every process. An unreadable Docker file does not spoil the fact that a PID is gone, and the sockets of the host's namespace say nothing about a pod's.

**The agent writes the scan record last.** A reader has the whole scan once it has that record and every sequence number from the start of the scan. Until then, positive sightings count. An unseen object counts as absent only when the scan record confirms coverage of its specific scope.

### Observed objects

An object is something the agent can point at, with a key made only of facts that cannot change while it exists. The keys are specific to Linux and say so. Another system's agent would supply its own.

| Object | Key | What is recorded about it |
|---|---|---|
| Process | Boot ID, PID, start time in clock ticks. | Executable path, command name, user, full cgroup path, network namespace and whether it is the host's, and any name the process itself publishes, with where that was read. Kernel threads and zombies are not processes here. From a command line one thing is kept, and only for a known interpreter: the file name of the script it runs. |
| Container | Runtime, the store it was read from, full container ID. | Its name, the pod name, namespace and UID where a kubelet made it, the container's name within the pod, Compose project and service. Each with its source. |
| Pod | The kubelet's pod directory it was read from, and the pod's UID. | Its name and namespace. A pod has processes that are in none of its named containers, its sandbox, and their cgroup names the pod by this UID. |
| Listening socket | Boot ID, network namespace, socket inode, and the scan that first saw it. | Protocol, family, the address and port as bound, the addresses that reaches, and the processes that hold it, with whether that list is complete. |
| Socket unit file | Its path. | The addresses it says systemd should listen on, the service it names, and whether it accepts connections itself. This is what a file says, not what the service manager is doing. |
| Established connection, found by a scan | Epoch, the scan that first saw it, network namespace, both addresses. | TCP state, which end this is when that can be told, the process holding it, and the kernel's identity for the socket when the scan could read it. |

A process's unit is not stored as a name. The whole cgroup path is, and the manager it belongs to, system or a user's. `foo.service/workers/a` is under `foo.service`, `db@blue.service` and `db@green.service` are different units, and a user's `worker.service` is not the system's. Those are a rule's business.

A process's key says nothing about which program it is. A process that replaces its program with another is the same process with a changed fact.

The start time in the key has the kernel's tick as its precision. Two processes that reuse a PID within one tick cannot be told apart, and the agent then reports the process with its start marked uncertain.

### Sightings

For each object, a scan produces one of two statements, and only when something differs from the scan before:

- **seen**, with the object's whole state. Written the first time and whenever a fact has changed.
- **unseen**. Written when an object that was there is not in this scan, and only if the scan was complete for the scope that would have shown it. It names that scope.

Each names its scan, and an unseen also names the last scan that had the object. The agent does not say "appeared", "ended" or "since". The times follow from the scans.

**When an object was there.** It is **certainly there** between two confirmations. A confirmation is a sighting, from any scan, or a whole scan that was complete for the object's scope and reported nothing about it: the agent writes only what differs, so silence from a scan that could see is a sighting. On either side the object is **maybe there**: back to the start of the last whole scan that could have seen it and did not, and forward to the end of the scan that missed it. After the most recent scan of a run, everything is "maybe" until the next scan confirms it.

- A process's start is the one exception on the early side: its start time is in its key, to the tick, so it is certainly there from then. Not when the agent marked the start uncertain. A start time later than the sighting that reports it is a contradiction, which is flagged, and the sighting is believed.
- Two processes with one PID in one boot cannot overlap. The later one's start is the latest the earlier one can have ended.

**What was known of it.** A process's key proves it was alive before the agent first looked. It proves nothing about which unit or container it was in then. A description holds from the scan that observed it to the last scan that confirms it unchanged. Between two scans that found a process in two places, and before the first look, the answer gives the nearest description and marks whatever it concludes from it as inferred.

Nothing else is claimed. A socket that was bound, served a connection and was closed between two scans was never seen, and no record pretends otherwise.

### Events

What the kernel reports as it happens is exact, and is recorded as an event and not a sighting:

- a connection **opened** by a process on this host
- a connection **accepted** by a process on this host
- a connection **closed**
- a connection attempt that **failed**

One more is not exact and says so: a connection **vanished**, when a scan no longer finds a connection the agent believed open. It names the scan that missed it and the last scan that had it, and the connection ended between those two. Every scan that covers a namespace is compared with the agent's open connections there, so a missed close does not leave a connection open for ever, and a scan that reports nothing confirms the ones still open.

Each has an occurrence ID, which the agent gives a connection when it sees it open: a counter, unique within the epoch. The epoch is on every record, so the pair names one connection of one run and nothing else. The kernel programs name a socket by its address in kernel memory. That address ties a close to its open inside the agent and goes no further, because the kernel uses it again for the next socket.

A scan reads `/proc`, which does not expose the socket cookie. A row found by a scan carries no identity. The agent ties it to an open connection by its addresses, and writes no row for a connection it saw open. A checkpoint restates each open connection as a row that does carry its occurrence. Across an agent restart the resolver does the tying: a row found by a run's first scan, on the addresses of a connection that was still open when the run before it stopped, is taken to be that connection. Nobody saw whether it is: the addresses could have been used again while the agent was down. An ending reported under an identity nothing opened, because the agent had forgotten the connection or a later run is reporting it, is tied by its addresses the same way.

A row is a connected socket: established, or half closed and not yet closed. A handshake that has not finished is not one. The row carries the state the kernel had it in. Two scans that find the same addresses under two sockets have found two connections.

A scan can find a connection before the program has accepted it: it waits in the listening socket's queue, fully made. The accept that follows names the same connection, and on one host it may follow by any length of time.

The agent keeps a bounded table of open connections. One pushed out of a full table is not known to be closed. It is found again as a row by the next scan that reads its namespace, and until such a scan every checkpoint says it was cut short.

A close that the kernel reported after a scan had read a namespace's table is of a socket the table still had, and no row is made of it. A close still waiting to be read when a scan found its connection gone is written as that connection's, with its exact time.

A process that an event names and no scan has described is read at once, and stated with no scan's number: many programs start, connect and exit inside one scan interval, and this is the only look at them there is. Its time is the record's own. A scan that had begun before that reading cannot say the process is gone, and a checkpoint restates it with no scan's number until a scan has had it.

Each event has the process as it was at that instant, by full key, or says the process could not be identified. It has the network namespace of the socket, the local address, the peer address as the socket has it, and the address the program asked for when that was captured.

An accept event names the process that accepted. That is the strongest evidence there is for who served a connection, and it does not depend on any scan having seen the listening socket.

### Translation evidence

When the kernel's connection tracker shows that a connection's destination was rewritten, that is recorded on the connection as evidence: the backend, where it was observed, and when. Not as the connection's "real" destination.

Two sources, kept apart:

- **At the time**, from the live probe, for a connection that opened while the agent watched.
- **From the dump taken at start**, which applies only to connections that the first scan found already open, and to no connection that opened later. A later connection that reuses the same addresses gets nothing from the dump. The resolver enforces this: a dump's backend is ignored on a connection an event opened, and on a row that the first scan of the epoch did not find.

The agent never states that a connection was not translated. It cannot know that. It states what evidence it found, and coverage says whether the source of that evidence was working.

### Coverage and heartbeat

A coverage record lists each capability and its state: **ok**, **degraded** with a reason, **absent** because the thing it reads is not on this host, or **expected and missing** when there is evidence it should be there.

A heartbeat is written every 30 seconds whether or not anything happened, with the ID of the last complete scan.

Coverage does not stay true by default. A producer was watching at V only if a heartbeat or a scan's record from one epoch exists on both sides of V, close enough together. The epoch's first record stands for the earlier one. Other records do not count: the kernel can keep reporting connections from an agent whose scanning has stopped. A producer that goes silent turns into "not known" after its last heartbeat, not into a quiet host.

A capability whose scope was not read whole in the latest scan is reported as degraded, with the scan's own reason. After a record could not be written, the agent states its coverage again, since the reader may not have the last statement.

Whether the agent was running and what it could see are two answers. The first is yes, uncertain or no. The second is every capability as last reported at or before V, with its state and reason, `ok` and `absent` included.

### Gaps and checkpoints

**A hole in the sequence is pending, not a loss.** Records can arrive out of order. A missing sequence number becomes a known loss when a gap record names it as discarded, or when the epoch ends in good order after it, which the agent says with a last record. Until then it is pending. One hole can be part lost and part pending.

**A hole puts everything after it in doubt, not only the moments beside it.** The missing record could have been the ending of any object, and that ending would hold from then on. So an object last stated before a hole is "maybe there" from its last confirmation before the hole, and the producer's coverage is uncertain, until a whole checkpoint restates what is alive. The missing record could as well have been a first sighting, or a change. So an object first stated after a hole may have been there since before it, and a description seen before a hole and again after it is not known to have held in between.

**A checkpoint restates everything in the agent's current picture:** every process, container, pod, listening socket and open connection it knows, each marked as a restatement, and each with the last scan that actually had it. For an object whose scope the latest scan could not read, that is an earlier scan. A checkpoint is the agent's memory. It is not a sighting, and a row in it claims no more than the scan it names. The checkpoint names the scan it was cut at, the sequence numbers it spans, and the count of each kind of object. Above a size limit it says it was cut short, and then it proves nothing about absence. One is written after each gap and every five minutes. A row for a connection the agent saw open carries that opening: when it happened, and where the connection tracker said the connection really went then. The row's process is then the process that opened or accepted it, and its end says which. A reader that no longer has the event learns from the row what the event said. The first scan of an epoch states everything it finds, which is that epoch's first inventory.

A consumer uses a checkpoint to conclude that something is absent only when the checkpoint is whole: begin and end present, no hole inside its span, counts matching, each object restated once, for the checkpoint's scan or an earlier one, not cut short, and the record of that scan arrived. The scan need not be whole: the inventory does not depend on what the scan itself reported, only on its time and its verdicts. A checkpoint that fails any of these still contributes its positive sightings. An inventory that reaches its count by naming one object twice is not whole.

What a whole checkpoint settles:

- An object stated before a hole and not restated ended between its last confirmation and the checkpoint's scan. Whether that scan itself covered the object's scope does not matter: the agent drops an object from its picture only when a scan that did cover it found it gone, and the missing record reports its absence. Each hole is settled by the first whole checkpoint after it, and a later hole needs its own.
- An open connection that began before the checkpoint's scan and is not restated, by its socket's identity or by its addresses, had ended by then.

**A checkpoint speaks only for its own epoch.** Two epochs from one producer that overlap in time mean two agents are running or a disk was cloned with its enrolment. The server stores both, lets neither revoke what the other saw, and flags the producer. Their connections are kept apart by boot, so the same addresses on two machines are two connections. The same producer, epoch and sequence number arriving twice with the same content is a retry and is dropped. With different content it is a conflict and is flagged.

### Samples

Resource counters travel as a second stream of the same run. It is one line per subject per tick, then a line for the tick, with sequence numbers of its own under the run's epoch. Record 0 and sample 0 of a run are two lines. A batch says which stream it is, and a line of one stream in a batch of the other is refused.

- `samples` is one subject at one moment: a `subject` and a map of `values`. A name ends in its unit, `_seconds` or `_bytes`, or in nothing for a count. Counters are written as read, gauges as they are.
- `tick` follows a tick's samples. It gives the tick's number in the run, the interval asked for, how late the tick was, and a scope result for each kind of subject. A scope result says what could not be read, by subject. A value missing from a sample is explained there and is never a zero.
- `gap` in this stream names sample lines the agent gave up. When the disk is full, it gives up samples before any record.

Samples are never among the records a map is made from. They have no part in holes, checkpoints, the roster or a scan's completeness. They share the log's positions and its publication, so "as known at K" means the same for both streams. Whether the agent reads counters at all is the `metrics` capability in its coverage.

Subjects:

| Subject | Named by | Counters from |
|---|---|---|
| `host` | the line's boot ID | `/proc/stat`, `loadavg`, `pressure/*`, `meminfo`, `vmstat`, `sys/fs/file-nr`, PID 1's `net/snmp` |
| `cgroup` | path and directory inode | cgroup v2, or a v1 controller only where its path for the cgroup's processes is the cgroup's own |
| `process` | its full key | `/proc/<pid>/stat`, checked against the key's start time at the read, and its open files |
| `disk` | kernel name, whole devices only | `/proc/diskstats` |
| `mount` | shortest mount point and device, local filesystems only | `statvfs` |
| `interface` | name and index, in the host's namespace | PID 1's `net/dev` |

A counter is compared only with the same subject's in the same boot. One that went down was reset.

### What has to be durable

Replay requires these durability guarantees.

- **On the agent:** its enrolment identity, and a bounded spool of records not yet acknowledged, each unchanged and with its original producer, epoch and sequence number. When the spool overflows, the agent drops records by priority and writes a gap record for what it dropped.
- **On the agent:** nothing else. The agent does not persist its picture of the host. After a restart it begins a new epoch, scans, and writes a full checkpoint. What happened while it was down is not covered, and the consumer knows that from the heartbeats.
- **On the server:** a record and its log position are stored before the record is acknowledged.

## What is concluded: rules

Everything in this part is computed by the resolver from the evidence above. Each rule has a name, the resolver has a version, and an answer says which rules produced each part of it. The reference resolver is the replay that comes with this contract, and the server runs the same code.

### How far an answer reaches

An answer at V uses, from each run of each agent, the records from the first record of the latest scan that began at or before `V − lookback − pair_skew − reach`, to the record of the first scan that began at or after `V + reach`. A run with no scan before that is read from its beginning, and one with no scan after it to its end. The answer also always uses the run's first record, which ties the run's clocks, and the run's latest coverage record before the range. A run that began after the range, or whose last record is before it, contributes its first record only: it is on the roster and covers nothing at V. So once a run is out of reach, the run after it no longer learns from its last picture: a connection held across that restart is, to the later run, one it found. Inside the range a missing sequence number is a hole. Outside it a sequence number is not read, and that is not a hole.

The reach is a rule with a setting, six minutes by default, and an answer names it among its rules. It exists so that an answer costs the same after a day of history as after an hour. A store can then fetch a run's range by sequence number, having placed its ends from the run's scan records alone, and give the resolver only those records. The answer is the same as from every record, because the resolver applies the rule to whatever it is given.

What it costs: evidence about a moment further than the reach from V does not inform V. That covers a close reported twenty minutes later, a scan that could first read a scope after an hour, a rival connection that ended long before, and the last picture of a run that ended long before. A connection only such evidence would confirm stays "possible". An object only such evidence would place stays unknown. With an agent that checkpoints on time, the agent's whole picture is restated within reach of every moment, so nothing it reported is lost to an answer.

The bound has one exception. A run with no scan that began at or after `V + reach` is read to its last record, however far past V that is. This happens when the agent stopped scanning after V but went on writing: its scans stalled while its connection events kept arriving, or it is the newest run and has not scanned past `V + reach` yet. A close reported twenty minutes after V can then confirm a connection at V. The newest run is read to its end anyway, so this costs nothing in reading. What it changes is which evidence counts: an answer at V near the end of a run whose scans stopped can be firmer than the same answer once the run scans again.

### Workloads

A workload is a grouping: "the thing an operator deployed". The first rules:

| Evidence on the process | Workload | Certainty |
|---|---|---|
| In a container a kubelet made | The pod's name with its generated suffix removed, in the pod's namespace, under the kubelet's host. | Inferred. The agent does not see who owns a pod. A bare pod really named `cache-1` is grouped as `cache`, and Deployments `api` and `api-zzzzzzzz` come out as one `api`. The answer says the name was derived and keeps each member's full pod name. |
| In a container with Compose labels | The Compose service, in its project, on its host. | Exact, as far as the labels are. |
| In another Docker or Podman container | The container's name, on its host. | Exact while the name stands. A renamed container is the same container. |
| In a container nothing describes, under a pod the kubelet's directory names | That pod's workload, in no container: the pod's sandbox process, or a container whose log does not exist yet. | Inferred, as for any pod. |
| In a container nothing describes, or that has no name | Its own group, known by the whole container ID. | Unknown. |
| Podman's monitor process, in a scope named after a described container | That container's workload, beside the container and not in it. | As the container's. |
| Under a systemd unit | The outermost unit under its manager, by full name and manager, on its host. A cgroup the service made below its unit is that service, whatever it is called. | Exact. |
| Under an instance of a template whose socket unit accepts connections itself | The template, `name@.service`. systemd starts one instance per connection and names it after the connection. | Inferred. |
| None of these, run by an interpreter whose script the agent could name | The script's file name, on its host. | Inferred. The agent keeps a script's name only when the argument reads as a file, and gives up at any option that takes code or a file of its own. |
| None of these | The executable's name, on its host. | Inferred, and weak: two scripts whose names could not be read, run by one interpreter, are one workload. |

A certainty of "exact" is for a placement that was observed at V. Where V falls before the first look at a process, or between two scans that found it or its container described differently, the workload is at best inferred.

A process names its container by ID only. When two stores on one host each describe a container with that ID, a kubelet's description wins over Docker's, since the kubelet's containers are known to Docker too, and over no other runtime's. Two descriptions that disagree on the workload any other way, or one of which has no name for it, leave the process in no workload, as "described twice". Two that agree on the workload and differ on the pod or the container give the workload and leave that part unsaid. Each member of a workload carries its own certainty and the rule that placed it. Guessing would be repeatable and wrong.

A pod, a container and a unit are stored objects with their own keys. The workload over them can be regrouped. When the server later learns who owns a pod, from any source, that is new evidence and a new rule, and no stored record changes.

Kubernetes workloads are grouped under the host whose kubelet made the pod. Joining the nodes of one cluster is a statement the server stores as evidence: "these producers are one cluster", from an operator or from a matching CA fingerprint, with the time it was learned. Until it exists, a Deployment across three nodes is three workloads with one name. That is wrong and visible. Guessing could merge two clusters, which is wrong and invisible.

A name a process publishes about itself is evidence on that process. A rule may use it to label or to group. It never replaces what the process is.

Whether `nginx.service` on thirty hosts is drawn as one node is a grouping the operator can turn on, stored with its date and reversible.

### Who served a connection

In this order, and the answer says which was used:

1. **Accepted: an accept event named the process.** Exact. The one exception is the service manager: with a unit that has systemd accept each connection and hand it to an instance, the accept is made by the service manager, which did not serve anything. Both PID 1 and a short-lived child running the service manager can accept on its behalf. Resolve the listening socket on that host and in that namespace.

   When the accepting process cannot be named at all, because it was gone before it could be read or the event carried no start time, the listening socket answers too: only a holder of that socket can accept on it. If the socket was certainly there and its holders agree, that is the server, by the listener and not by the accept.
2. **Held when found: a scan found the server end of an established connection in a process's hands.** Nobody saw the accept, and a connected socket can be passed on. This is not called accepted. It is also the answer when an accept event could not name its process and a scan later found the socket held: the first holder found, and not as the acceptor.
3. **Listener: a listening socket was certainly there when the connection opened,** seen on that address in that namespace before and after with nothing missing between, and every socket that could have been on the address agrees. Then its holders. If they are all in one workload, that workload. If the sockets are certain and their holders are not one workload, or a list was cut, the holders are shown and the workload is unknown.
4. **Listener when found:** the same lookup for a connection that a scan found already open. The socket listening when it was found may not be the one that accepted it, before the agent was watching.
5. **Candidates,** when something is in doubt: a socket that may have been on the address, first seen after the connection or last seen before it, a socket whose holders changed between the scans on either side, or a holder that was itself in two workloads on either side. Every workload that could have served is named, and none is chosen.
6. **Otherwise the address alone.**

A connection that opened between two scans, to a port that one socket held before and another after, has two candidates and no answer. The resolver says so.

A socket held only by the service manager is shown as that. The list of holders has to be whole to say that. If exactly one socket unit file that was certainly there and unchanged at the time names the very address the socket is bound to, family included, the answer adds "the unit file names `ssh`" as an inference. It is not called the owner. A file that had been deleted, or that names another address on the same port, hints at nothing. A socket with no holder on record is not called the service manager's.

A loopback address is looked for in the client's own network namespace only. A link-local address is looked for on the client's own host only, because the stored address does not say which link.

### The two ends of one connection

Two records are the two ends of one connection when their addresses mirror each other, one is a server end and the other a client end or an end whose direction nothing showed, the two were open at the same time, their starts are within the clock uncertainty of the two hosts, and no other record could be the partner of either. Then they are one connection, counted once.

On one host there is one clock, and it has an order: a connection is established at its client before its server can accept it, so an accept a second before the open is another connection, and so is an end that had closed before the other opened. An end that a scan found already established, before the other end opened, is another connection too.

A pair is one connection with one lifetime. It began when the first of its ends was known, and it ended when an end reported its ending. An end whose host's records merely stop says nothing about the other.

This is settled from all the evidence the reach selects at K, before the window before V is applied. Otherwise the width of the window would decide which accept a connection belonged to, by hiding a rival that had already closed.

The same four addresses in one network namespace of one boot cannot be two live connections. When they are opened again, the earlier connection had ended, whether or not its close was reported, and no scan from then on speaks for it.

When there is more than one candidate, the client's connection is drawn to the candidates, the workloads of every accept that could be its other end, and each server end is drawn from the client's address. A listening socket's name is not used to paper over it.

A close for a socket that no event opened and no scan found still proves there was a connection. It is drawn with its direction and its process unknown.

### Classes of connection

Connections whose client is the host's own node agent, the kubelet or k3s, are a class the map shows apart. The class is defined by who the client is: a program of that name running on the host itself, in the host's network namespace and in no container. A tenant's program that happens to be called `kubelet` is not it. The class says nothing about purpose: one k3s process probes a pod and calls its API on the same address, and a connection does not show which.

## Resolution rules and limits


1. **Naming and grouping belong to the resolver.** Changing a naming rule requires no agent upgrade.
2. **A producer is an enrolment, not a machine ID.** A cloned disk that keeps its enrolment shows up as overlapping epochs and is flagged. It is not fenced off.
3. **IDs are 128 bits.** Each field in the hash has a type and a length, so a separator inside a field cannot change where the next field begins. The model supplies golden vectors.
4. **Sampling is the method.** Listening sockets and placements are known scan by scan. What lives and dies inside one scan interval is not seen, unless a kernel event shows it.
5. **No probe on process exit.** A process's end is bounded by two scans. An exit probe would give the instant and would be one more program in a production kernel.
6. **Containers are known through running processes and through the files of the three supported sources.** A stopped container is not reported. A Docker daemon with a moved data directory and rootless Podman are reported as coverage the agent lacks, with the count of containers it could not describe.
7. **One routing domain.** Pairing two ends across hosts assumes an address means the same thing on both. Fleets with overlapping private networks behind address translation are not handled, and the pairing rule refuses when a match is not unique.

   Additional limits apply to these observations.

   - An address is stored without its IPv6 zone. Two connections on two interfaces with the same link-local addresses and ports are one key.
   - A wall clock that steps during a run is flagged. Pairing that run's connections with another host's is then off by the step.
   - Candidates and holders are named by workload. Two candidate sockets in one workload are one entry.
   - A listening socket's record has no protocol field. Only TCP is collected.
   - The agent reads a process in several steps and checks at the end that it is still the same process running the same program. A sample that changed is read once more and then counted as unread, which makes that scan's process list incomplete. A start time is never marked uncertain by this agent.
   - A scan that runs out of its time budget starts again from the lowest PID next time. A host too large for the budget never gets a complete process list. The scan budget is two seconds.
   - A socket bound to every address is recorded with each address it reaches, up to 256 per family in a namespace. Beyond that the namespace's sockets are reported incomplete. A host with thousands of local addresses, as an IPVS proxy makes, needs the addresses stated once per namespace instead.
   - Kernel events are stamped on the kernel's monotonic clock and given a boot-clock time when they are read, a tenth of a second later as a rule. A host that suspends between the two gets the event dated after the suspend. A record's wall-clock time is likewise the one at reading.
   - A translation seen as a connection is made is looked up when its event is read. If the same addresses were used twice within that tenth of a second, the two sources disagree and neither is used. If only one saw it, the second connection's backend can be put on the first.
   - The tracker's table is read once at start, and the first scan a moment later. A connection that closed in between and whose addresses were used again at once gets the old backend.
   - Zones of the connection tracker are not read. Two flows with the same addresses and two backends are both left out.
   - A socket handed from one process to another while the scan walks open files can be missed in both, and a socket in flight between two processes is in neither. In a namespace that can no longer be read, such a socket is reported gone.
   - An acceptor that nothing can name is answered by the listening socket's holders at the scans around it. A process that was handed the listening socket, accepted, and exited between two scans is not among them.
   - A scan that takes longer than the kernel's event buffer holds, at ten thousand connections a second, loses events. The loss is counted and coverage says so.
   - A connection's translated source address, where the kernel rewrites that too, is not kept. Its two ends are then drawn as two halves.
   - The record file is rotated by size. A reader that falls two rotations behind has lost records without a gap record for them. Acknowledged delivery uses the spool.
   - Process records identify a container by ID. Pod records identify a pod by UID. A container names its pod by name.
8. **Checkpoints every five minutes, heartbeats every 30 seconds.** Both are settings. The checkpoint interval must stay below the resolver's reach, so that every answer has a checkpoint within reach.
9. **Request records are reserved.** A reference to a process requires its full key at request time. A connection reference requires its occurrence ID.
10. **Metrics name their subject once, as the kernel names it:** a cgroup by its path and its directory's inode, a process by its full key, an interface by its name and index. The identifiers survive agent restarts. Multiple workers in one cgroup share one metric subject.

## What the stored shape needs

A presence flag on a pair of workloads cannot distinguish concurrent connections, represent a bounded ending or record a gap in coverage. The store needs both of the following.

- the evidence as it arrived, unchanged, with the server's log position
- a derived graph for fast reading, rebuilt from the evidence when the rules change

## The replay cases

Each is a hand-written sequence of records with its delivery order, a set of `(V, K)` pairs, and the expected answer at each: objects, workloads, edges, how sure, and coverage. Where two real histories give the same records, the expected answer is "unknown" and the case says so.

The resolver tests exercise identity, connection matching and coverage. The cost benchmark times a separate replay over thirty simulated hosts.

**Identity**

1. A pod is replaced by another of the same Deployment, with an overlap, with a gap that complete scans prove, and with a handoff no scan saw.
2. A PID is reused: a late event from the first process arrives after the second appears, a PID reused across a reboot, and an event with no usable start time.
3. Two hosts each run a kubelet with a `backend`: two workloads until an association is stored, one afterwards, and the answer for an earlier K unchanged.
4. A process's container files appear one scan after the process: one process throughout, its workload inferred later, and the earlier K still showing it ungrouped.
5. A pod gains a second container: the workload is unchanged.
6. `db@blue` and `db@green`, a user's unit and the system's with one name, a worker in a sub-cgroup of its unit.
7. A host's `redis-server` unit and a pod running the same program: two workloads.
8. A container renamed without restarting, and a container removed and created again with the same name.
9. Two scripts under one interpreter: one workload, marked weak, when their names could not be read, and two when they could.

**Who served a connection**

10. A port changes hands with every event observed: each connection has its server.
11. The same, with the connection opening between two scans and no accept event: two candidates, unknown.
12. A connection accepted by A that stays open after B takes the port: still A.
13. The service manager holds ports 22 and 111: before the service starts, after it has taken the socket, and with a unit that accepts connections itself. Checked through the final answer, not through the records.
14. Two containers of one pod, one calling the other: one workload, one connection counted once, the two placements told apart.
15. One k3s process connects to one pod twice: two connections, both kept, same class.
16. Two sockets bound to one port with port sharing: the holders are shown, the workload unknown unless they agree.

**Connections**

17. A close is missed and found by a later scan, and the same addresses are then used again: two connections when a scan between them shows the first gone, one unknown continuation when none does.
18. A connection open before the agent started, with a translation in the startup dump. Then a new connection on the same addresses: it gets nothing from the dump.
19. A connection found by a scan whose listening socket is gone: which end this is, unknown.
20. Both ends seen on one host. Both ends seen on two hosts with skewed clocks. Two candidates for one end: left unpaired.

**Seeing and not seeing**

21. An incomplete scan: nothing is unseen because of it, and its positive sightings count.
22. The agent restarts: a process in the new checkpoint is the same process, the time between is not covered, and what its sockets did then is unknown.
23. A record arrives late, filling a hole: the answer for the earlier K is unchanged and the later K has it.
24. A record is lost for good, in the middle and at the tail.
25. A checkpoint with a record missing from its middle, and one cut off by a restart: neither removes anything.
26. A producer stops sending: after its last heartbeat the host is not known, not quiet.
27. Two epochs from one producer overlap: both stored, neither revokes, the producer flagged.
28. The wall clock steps back an hour: order holds.

**Mixed Kubernetes and systemd topology**

29. The same fixture exercises seven conditions together. A pod lacks a service-account token, two containers share a frontend pod, one k3s process makes a call and a probe, and a service appears in every scan. Some connections predate observation, the service manager holds two ports, and a host unit and a pod run the same database program.

## Collection and replay

The edge scorer uses the resolver's answer. The fault lab builds each case at its decision time and counts attempted and completed scans from the agent statistics.

The agent uses a trusted directory handle for each metadata source, reads only named fields and keeps raw container-file text out of records and errors. It reads no files from inside a container. Every scan has a total budget, and netlink requests must avoid loading kernel modules. When a safe read fails, the agent marks the affected scope incomplete and reports the degraded capability.

A socket unit inferred from its file remains an inference. Historical answers require retention of the evidence for the requested time.
