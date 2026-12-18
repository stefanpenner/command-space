------------------------------ MODULE Launcher ------------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Apps,       \* Finite set of application identifiers, e.g. {"a1", "a2", "b1"}
    Queries,    \* Finite set of queries, e.g. {"", "a", "b", "z"}
    MaxEpoch,   \* Bound on panel show epochs for finite model checking
    MaxVer,     \* Bound on filesystem catalog versions
    MaxFrec,    \* Bound on frecency scores
    NULL        \* Sentinel model value

VARIABLES
    panel,                  \* "Hidden" | "Visible"
    show_epoch,             \* Monotonic session ID incremented on each Show
    query,                  \* Current search input string
    results,                \* Ranked & filtered sequence of matching apps (when Visible)
    selected_idx,           \* 0 (none) or 1..Len(results)
    frecency,               \* [Apps -> 0..MaxFrec]
    disk_catalog,           \* Current set of .app bundles on disk
    disk_ver,               \* Monotonic version of disk_catalog
    index_catalog,          \* Snapshot currently loaded on the UI thread
    index_ver,              \* Version of index_catalog
    scans_in_flight,        \* Set of concurrent background scans [ver |-> 1..MaxVer, cat |-> SUBSET Apps]
    pending_resign_epochs,  \* Delayed macOS windowDidResignKey notifications in flight
    launch_in_flight,       \* SUBSET Apps currently being opened by NSWorkspace
    last_launch             \* NULL or [app |-> Apps, query |-> Queries, ver |-> 0..MaxVer]

vars == <<
    panel, show_epoch, query, results, selected_idx, frecency,
    disk_catalog, disk_ver, index_catalog, index_ver,
    scans_in_flight, pending_resign_epochs, launch_in_flight, last_launch
>>

\* ---------------------------------------------------------------------------
\* Deterministic fuzzy-match abstraction and ranking
\* ---------------------------------------------------------------------------

AppRank(a) ==
    CASE a = "a1" -> 1
      [] a = "a2" -> 2
      [] a = "b1" -> 3
      [] OTHER    -> 99

Matches(a, q) ==
    CASE q = ""  -> TRUE
      [] q = "a" -> a \in {"a1", "a2"}
      [] q = "b" -> a = "b1"
      [] q = "z" -> FALSE
      [] OTHER   -> FALSE

HigherRank(a, b, frec) ==
    \/ frec[a] > frec[b]
    \/ (frec[a] = frec[b] /\ AppRank(a) < AppRank(b))

RECURSIVE SortByRank(_, _)
SortByRank(S, frec) ==
    IF S = {} THEN <<>>
    ELSE LET best == CHOOSE x \in S : \A y \in S \ {x} : HigherRank(x, y, frec)
         IN <<best>> \o SortByRank(S \ {best}, frec)

RankAndFilter(q, cat, frec) ==
    SortByRank({a \in cat : Matches(a, q)}, frec)

\* When an async index refresh arrives while the panel is open, preserve the
\* currently highlighted app if it is still present; otherwise clamp in bounds.
PreserveSelection(old_res, old_idx, new_res) ==
    IF Len(new_res) = 0 THEN 0
    ELSE IF old_idx \in 1..Len(old_res) THEN
        LET prev_app == old_res[old_idx]
        IN IF \E i \in 1..Len(new_res) : new_res[i] = prev_app
           THEN CHOOSE i \in 1..Len(new_res) : new_res[i] = prev_app
           ELSE IF old_idx <= Len(new_res) THEN old_idx ELSE Len(new_res)
    ELSE 1

\* ---------------------------------------------------------------------------
\* Initial State
\* ---------------------------------------------------------------------------

Init ==
    /\ panel = "Hidden"
    /\ show_epoch = 0
    /\ query = ""
    /\ results = <<>>
    /\ selected_idx = 0
    /\ frecency = [a \in Apps |-> 0]
    /\ disk_catalog = {"a1", "b1"}
    /\ disk_ver = 1
    /\ index_catalog = {"a1", "b1"}
    /\ index_ver = 1
    /\ scans_in_flight = {}
    /\ pending_resign_epochs = {}
    /\ launch_in_flight = {}
    /\ last_launch = NULL

\* ---------------------------------------------------------------------------
\* Actions
\* ---------------------------------------------------------------------------

HotkeyToggleOn ==
    /\ panel = "Hidden"
    /\ show_epoch < MaxEpoch
    /\ LET res == RankAndFilter("", index_catalog, frecency)
       IN /\ panel' = "Visible"
          /\ show_epoch' = show_epoch + 1
          /\ query' = ""
          /\ results' = res
          /\ selected_idx' = IF Len(res) > 0 THEN 1 ELSE 0
    /\ UNCHANGED <<frecency, disk_catalog, disk_ver, index_catalog, index_ver,
                   scans_in_flight, pending_resign_epochs, launch_in_flight, last_launch>>

HidePanel(enqueue_resign) ==
    /\ panel' = "Hidden"
    /\ query' = ""
    /\ results' = <<>>
    /\ selected_idx' = 0
    /\ pending_resign_epochs' =
        IF enqueue_resign THEN pending_resign_epochs \cup {show_epoch}
        ELSE pending_resign_epochs

HotkeyToggleOff ==
    /\ panel = "Visible"
    /\ HidePanel(TRUE)
    /\ UNCHANGED <<show_epoch, frecency, disk_catalog, disk_ver, index_catalog, index_ver,
                   scans_in_flight, launch_in_flight, last_launch>>

Escape ==
    /\ panel = "Visible"
    /\ HidePanel(TRUE)
    /\ UNCHANGED <<show_epoch, frecency, disk_catalog, disk_ver, index_catalog, index_ver,
                   scans_in_flight, launch_in_flight, last_launch>>

UserClickOutside ==
    /\ panel = "Visible"
    /\ HidePanel(FALSE)
    /\ UNCHANGED <<show_epoch, frecency, disk_catalog, disk_ver, index_catalog, index_ver,
                   scans_in_flight, launch_in_flight, last_launch>>

\* Delayed macOS windowDidResignKey notification carrying the show_epoch from
\* when the panel was previously shown. Epoch guard ensures a stale notification
\* can never dismiss a freshly opened panel.
DelayedResignKey(e) ==
    /\ e \in pending_resign_epochs
    /\ IF panel = "Visible" /\ e = show_epoch
       THEN /\ panel' = "Hidden"
            /\ query' = ""
            /\ results' = <<>>
            /\ selected_idx' = 0
       ELSE UNCHANGED <<panel, query, results, selected_idx>>
    /\ pending_resign_epochs' = pending_resign_epochs \ {e}
    /\ UNCHANGED <<show_epoch, frecency, disk_catalog, disk_ver, index_catalog, index_ver,
                   scans_in_flight, launch_in_flight, last_launch>>

TypeQuery(q) ==
    /\ panel = "Visible"
    /\ q \in Queries
    /\ q # query
    /\ LET res == RankAndFilter(q, index_catalog, frecency)
       IN /\ query' = q
          /\ results' = res
          /\ selected_idx' = IF Len(res) > 0 THEN 1 ELSE 0
    /\ UNCHANGED <<panel, show_epoch, frecency, disk_catalog, disk_ver, index_catalog,
                   index_ver, scans_in_flight, pending_resign_epochs, launch_in_flight, last_launch>>

MoveDown ==
    /\ panel = "Visible"
    /\ Len(results) > 0
    /\ selected_idx' = (selected_idx % Len(results)) + 1
    /\ UNCHANGED <<panel, show_epoch, query, results, frecency, disk_catalog, disk_ver,
                   index_catalog, index_ver, scans_in_flight, pending_resign_epochs,
                   launch_in_flight, last_launch>>

MoveUp ==
    /\ panel = "Visible"
    /\ Len(results) > 0
    /\ selected_idx' = IF selected_idx = 1 THEN Len(results) ELSE selected_idx - 1
    /\ UNCHANGED <<panel, show_epoch, query, results, frecency, disk_catalog, disk_ver,
                   index_catalog, index_ver, scans_in_flight, pending_resign_epochs,
                   launch_in_flight, last_launch>>

ConfirmLaunch ==
    /\ panel = "Visible"
    /\ selected_idx \in 1..Len(results)
    /\ LET target == results[selected_idx]
       IN /\ frecency' = [frecency EXCEPT ![target] = IF @ < MaxFrec THEN @ + 1 ELSE @]
          /\ launch_in_flight' = launch_in_flight \cup {target}
          /\ last_launch' = [app |-> target, query |-> query, ver |-> index_ver]
    /\ HidePanel(TRUE)
    /\ UNCHANGED <<show_epoch, disk_catalog, disk_ver, index_catalog, index_ver, scans_in_flight>>

OsLaunchComplete(a) ==
    /\ a \in launch_in_flight
    /\ launch_in_flight' = launch_in_flight \ {a}
    /\ UNCHANGED <<panel, show_epoch, query, results, selected_idx, frecency,
                   disk_catalog, disk_ver, index_catalog, index_ver,
                   scans_in_flight, pending_resign_epochs, last_launch>>

\* Background filesystem changes and async index scans
DiskInstall(a) ==
    /\ a \in Apps \ disk_catalog
    /\ disk_ver < MaxVer
    /\ disk_catalog' = disk_catalog \cup {a}
    /\ disk_ver' = disk_ver + 1
    /\ UNCHANGED <<panel, show_epoch, query, results, selected_idx, frecency,
                   index_catalog, index_ver, scans_in_flight, pending_resign_epochs,
                   launch_in_flight, last_launch>>

DiskUninstall(a) ==
    /\ a \in disk_catalog
    /\ disk_ver < MaxVer
    /\ disk_catalog' = disk_catalog \ {a}
    /\ disk_ver' = disk_ver + 1
    /\ UNCHANGED <<panel, show_epoch, query, results, selected_idx, frecency,
                   index_catalog, index_ver, scans_in_flight, pending_resign_epochs,
                   launch_in_flight, last_launch>>

StartScan ==
    /\ Cardinality(scans_in_flight) < 2
    /\ index_ver < disk_ver
    /\ ~(\E s \in scans_in_flight : s.ver = disk_ver)
    /\ scans_in_flight' = scans_in_flight \cup {[ver |-> disk_ver, cat |-> disk_catalog]}
    /\ UNCHANGED <<panel, show_epoch, query, results, selected_idx, frecency,
                   disk_catalog, disk_ver, index_catalog, index_ver,
                   pending_resign_epochs, launch_in_flight, last_launch>>

ApplyScan(s) ==
    /\ s \in scans_in_flight
    /\ IF s.ver > index_ver
       THEN /\ index_catalog' = s.cat
            /\ index_ver' = s.ver
            /\ IF panel = "Visible"
               THEN LET new_res == RankAndFilter(query, s.cat, frecency)
                    IN /\ results' = new_res
                       /\ selected_idx' = PreserveSelection(results, selected_idx, new_res)
               ELSE UNCHANGED <<results, selected_idx>>
       ELSE UNCHANGED <<index_catalog, index_ver, results, selected_idx>>
    /\ scans_in_flight' = scans_in_flight \ {s}
    /\ UNCHANGED <<panel, show_epoch, query, frecency, disk_catalog, disk_ver,
                   pending_resign_epochs, launch_in_flight, last_launch>>

Next ==
    \/ HotkeyToggleOn
    \/ HotkeyToggleOff
    \/ Escape
    \/ UserClickOutside
    \/ \E e \in pending_resign_epochs : DelayedResignKey(e)
    \/ \E q \in Queries : TypeQuery(q)
    \/ MoveDown
    \/ MoveUp
    \/ ConfirmLaunch
    \/ \E a \in launch_in_flight : OsLaunchComplete(a)
    \/ \E a \in Apps : DiskInstall(a)
    \/ \E a \in Apps : DiskUninstall(a)
    \/ StartScan
    \/ \E s \in scans_in_flight : ApplyScan(s)

AnyApplyScan == \E s \in scans_in_flight : ApplyScan(s)

Spec ==
    /\ Init
    /\ [][Next]_vars
    /\ WF_vars(StartScan)
    /\ WF_vars(AnyApplyScan)
    /\ \A a \in Apps : WF_vars(OsLaunchComplete(a))
    /\ \A e \in 0..MaxEpoch : WF_vars(DelayedResignKey(e))

\* ---------------------------------------------------------------------------
\* Safety Invariants
\* ---------------------------------------------------------------------------

TypeOK ==
    /\ panel \in {"Hidden", "Visible"}
    /\ show_epoch \in 0..MaxEpoch
    /\ query \in Queries
    /\ selected_idx \in 0..Cardinality(Apps)
    /\ frecency \in [Apps -> 0..MaxFrec]
    /\ disk_catalog \subseteq Apps
    /\ disk_ver \in 1..MaxVer
    /\ index_catalog \subseteq Apps
    /\ index_ver \in 1..MaxVer
    /\ pending_resign_epochs \subseteq 0..MaxEpoch
    /\ launch_in_flight \subseteq Apps

SelectionInBounds ==
    IF panel = "Hidden"
    THEN selected_idx = 0 /\ query = "" /\ results = <<>>
    ELSE IF Len(results) = 0
         THEN selected_idx = 0
         ELSE selected_idx \in 1..Len(results)

ResultsConsistent ==
    panel = "Visible" => results = RankAndFilter(query, index_catalog, frecency)

IndexVersionBounded ==
    index_ver <= disk_ver

NoDuplicateResults ==
    \A i, j \in 1..Len(results) : i # j => results[i] # results[j]

LastLaunchValid ==
    last_launch # NULL =>
        /\ Matches(last_launch.app, last_launch.query)
        /\ last_launch.ver <= index_ver

PendingResignNeverFuture ==
    \A e \in pending_resign_epochs : e <= show_epoch

\* ---------------------------------------------------------------------------
\* Action Properties (Temporal Safety)
\* ---------------------------------------------------------------------------

\* Index version never regresses
IndexMonotonic ==
    [][index_ver' >= index_ver]_vars

\* Frecency never decreases
FrecencyMonotonic ==
    [][\A a \in Apps : frecency'[a] >= frecency[a]]_vars

\* A delayed resign from an older show_epoch can NEVER close a newly opened panel
StaleResignCannotCloseFreshPanel ==
    [][\A e \in pending_resign_epochs :
        (DelayedResignKey(e) /\ panel = "Visible" /\ e < show_epoch) => panel' = "Visible"]_vars

\* Confirming a launch always immediately hides the panel so it never blocks the target app
LaunchAlwaysHidesPanel ==
    [][ConfirmLaunch => panel' = "Hidden"]_vars

\* ---------------------------------------------------------------------------
\* Liveness Properties
\* ---------------------------------------------------------------------------

\* Every background index scan eventually finishes and applies
ScanEventuallyCompletes ==
    (scans_in_flight # {}) ~> (scans_in_flight = {})

\* Once disk stops mutating, the UI index catches up to disk_ver
IndexEventuallyCatchesUp ==
    (index_ver < disk_ver) ~> (index_ver = disk_ver)

\* Every in-flight OS app launch eventually finishes
LaunchesEventuallyComplete ==
    \A a \in Apps : (a \in launch_in_flight) ~> (a \notin launch_in_flight)

=============================================================================
