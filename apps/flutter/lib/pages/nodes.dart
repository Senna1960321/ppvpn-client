// Nodes (design DesktopNodes): the tool row (test method, refresh, test
// all), the table card (current mark, node with flag, tier tag, region,
// lines in failover order, latency pill) and the footer card with the
// selected node's local proxy. Click selects a row, double-click makes it
// the current node. Not in the prototype: the search field and the row
// context menu.

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import '../app_state.dart';
import '../node_identity.dart';
import '../src/rust/api.dart' as rust;
import '../strings.dart';
import '../theme.dart';
import '../widgets.dart';
import 'overview.dart';

class NodesPage extends StatefulWidget {
  const NodesPage({super.key, required this.app});

  final AppState app;

  @override
  State<NodesPage> createState() => _NodesPageState();
}

enum _RefreshFeedback { none, done, failed }

class _NodesPageState extends State<NodesPage> {
  rust.UiProbeMethod _method = rust.UiProbeMethod.icmp;
  rust.UiProbeMethod? _lastTestMethod;
  String? _selectedRow;
  bool _testing = false;
  bool _refreshing = false;
  _RefreshFeedback _refreshFeedback = _RefreshFeedback.none;
  Timer? _refreshReset;

  AppState get app => widget.app;

  @override
  void dispose() {
    _refreshReset?.cancel();
    super.dispose();
  }

  Future<void> _testAll() async {
    setState(() {
      _testing = true;
      _lastTestMethod = _method;
    });
    await app.testAll(_method);
    if (mounted) setState(() => _testing = false);
  }

  Future<void> _refreshNodes() async {
    if (_refreshing) return;
    _refreshReset?.cancel();
    setState(() {
      _refreshing = true;
      _refreshFeedback = _RefreshFeedback.none;
    });
    final ok = await app.refreshNodes();
    if (!mounted) return;
    setState(() {
      _refreshing = false;
      _refreshFeedback = ok ? _RefreshFeedback.done : _RefreshFeedback.failed;
    });
    _refreshReset = Timer(const Duration(milliseconds: 1600), () {
      if (mounted) setState(() => _refreshFeedback = _RefreshFeedback.none);
    });
  }

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: app.snapshot,
    builder: (context, snapshot, _) {
      final limited = LimitedAccess.of(snapshot);
      if (limited != null) return limited;
      return ValueListenableBuilder(
        valueListenable: app.nodes,
        builder: (context, nodes, _) {
          // A refreshed profile can remove the inspected row. Follow the
          // current node again, even if the removed ID later reappears.
          if (_selectedRow != null && app.nodeById(_selectedRow) == null) {
            _selectedRow = null;
          }
          if (nodes.isEmpty) {
            return LoadingNodes(snapshot: snapshot, onRetry: app.refreshNodes);
          }
          final selectedRow = _selectedRow ?? snapshot.selectedNodeId;
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              _Tools(
                method: _method,
                onMethod: (method) => setState(() {
                  _method = method;
                  _lastTestMethod = null;
                }),
                testing: _testing,
                canTest: snapshot.standardReady,
                onTestAll: _testAll,
                refreshing: _refreshing,
                refreshFeedback: _refreshFeedback,
                onRefresh: _refreshNodes,
              ),
              if (_method == rust.UiProbeMethod.icmp &&
                  _lastTestMethod == rust.UiProbeMethod.icmp &&
                  !_testing)
                _IcmpTimeoutHint(app: app, nodes: nodes),
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: Tokens.pageInset,
                  ),
                  child: _Table(
                    app: app,
                    nodes: nodes,
                    current: snapshot.selectedNodeId,
                    selected: selectedRow,
                    onSelect: (id) => setState(() => _selectedRow = id),
                  ),
                ),
              ),
              _Footer(
                app: app,
                node: app.nodeById(selectedRow),
                count: nodes.length,
                testing: _testing,
              ),
            ],
          );
        },
      );
    },
  );
}

class _Tools extends StatelessWidget {
  const _Tools({
    required this.method,
    required this.onMethod,
    required this.testing,
    required this.canTest,
    required this.onTestAll,
    required this.refreshing,
    required this.refreshFeedback,
    required this.onRefresh,
  });

  final rust.UiProbeMethod method;
  final ValueChanged<rust.UiProbeMethod> onMethod;
  final bool testing;
  final bool canTest;
  final VoidCallback onTestAll;
  final bool refreshing;
  final _RefreshFeedback refreshFeedback;
  final VoidCallback onRefresh;

  @override
  Widget build(BuildContext context) {
    final s = S.current;
    final refreshLabel = refreshing
        ? s('refreshingNodes')
        : switch (refreshFeedback) {
            _RefreshFeedback.none => s('refreshNodes'),
            _RefreshFeedback.done => '✓ ${s('refreshedNodes')}',
            _RefreshFeedback.failed => s('refreshFailed'),
          };
    return Padding(
      padding: const EdgeInsets.fromLTRB(
        Tokens.pageInset,
        0,
        Tokens.pageInset,
        12,
      ),
      child: Wrap(
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        runSpacing: 8,
        children: [
          Segmented(
            label: s('probe'),
            options: const [
              (rust.UiProbeMethod.icmp, 'Ping'),
              (rust.UiProbeMethod.tcp, 'TCP'),
              (rust.UiProbeMethod.connect, 'Connect'),
            ],
            value: method,
            onChanged: onMethod,
          ),
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Button(
                kind: ButtonKind.secondary,
                label: refreshLabel,
                onPress: refreshing ? null : onRefresh,
              ),
              const SizedBox(width: 8),
              Button(
                kind: ButtonKind.primary,
                height: Tokens.controlHeight,
                label: s('testAll'),
                onPress: testing || !canTest ? null : onTestAll,
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _IcmpTimeoutHint extends StatelessWidget {
  const _IcmpTimeoutHint({required this.app, required this.nodes});

  final AppState app;
  final List<rust.UiNode> nodes;

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: app.latency,
    builder: (context, latency, _) {
      if (nodes.isEmpty ||
          !nodes.every((node) => latency[node.id] is LatencyTimeout)) {
        return const SizedBox.shrink();
      }
      final t = Tokens.of(context);
      return Padding(
        padding: const EdgeInsets.fromLTRB(
          Tokens.pageInset,
          0,
          Tokens.pageInset,
          10,
        ),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          decoration: BoxDecoration(
            color: t.warnSoft,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: t.warn.withValues(alpha: 0.25)),
          ),
          child: Text(
            S.current('icmpAllTimeoutHint'),
            style: t.note.copyWith(color: t.t2),
          ),
        ),
      );
    },
  );
}

class _Table extends StatelessWidget {
  const _Table({
    required this.app,
    required this.nodes,
    required this.current,
    required this.selected,
    required this.onSelect,
  });

  final AppState app;
  final List<rust.UiNode> nodes;
  final String? current;
  final String? selected;
  final ValueChanged<String> onSelect;

  @override
  Widget build(BuildContext context) => LayoutBuilder(builder: _table);

  Widget _table(BuildContext context, BoxConstraints box) {
    final t = Tokens.of(context);
    final s = S.current;
    final head = t.note.copyWith(fontWeight: FontWeight.w500);
    // Keep space for the flag and name. On narrow windows, stack each
    // region above its routes rather than losing the only flexible column.
    final scale = math.max(
      1.0,
      MediaQuery.textScalerOf(context).scale(12) / 12,
    );
    // The latency pill and the name both grow with text size. Reserve
    // their extra space before moving the routes into a separate column.
    final extra = (84 + 100) * (scale - 1);
    final compact = box.maxWidth < (s.zh ? 640 : 700) + extra;
    final stacked = box.maxWidth < (s.zh ? 430 : 454) + extra;
    final padding = EdgeInsets.symmetric(horizontal: compact ? 8 : 16);
    Widget cells(List<Widget> c, {bool header = false}) => Row(
      spacing: compact ? 6 : 12,
      children: [
        SizedBox(width: compact ? 16 : 20, child: c[0]),
        if (stacked)
          Expanded(
            child: header
                ? c[1]
                : Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      c[1],
                      Row(
                        spacing: 6,
                        children: [
                          SizedBox(width: s.zh ? 52 : 76, child: c[2]),
                          Flexible(child: c[3]),
                          Flexible(child: c[4]),
                        ],
                      ),
                    ],
                  ),
          )
        else ...[
          Expanded(child: c[1]),
          SizedBox(width: s.zh ? 52 : 76, child: c[2]),
        ],
        if (!stacked && compact)
          SizedBox(
            width: 116,
            child: header
                ? Text(
                    '${s('colRegion')} / ${s('colRoutes')}',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: head,
                  )
                : Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [c[3], c[4]],
                  ),
          )
        else if (!stacked) ...[
          SizedBox(width: s.zh ? 68 : 104, child: c[3]),
          SizedBox(width: 150, child: c[4]),
        ],
        SizedBox(
          width: 84 * scale,
          child: Align(alignment: Alignment.centerRight, child: c[5]),
        ),
      ],
    );
    return CardBox(
      child: Column(
        children: [
          Container(
            height: Tokens.tableHeaderHeight,
            padding: padding,
            decoration: BoxDecoration(
              color: t.sunk,
              border: Border(bottom: BorderSide(color: t.hair)),
            ),
            child: cells([
              const SizedBox(),
              Text('${s('colName')} · ${nodes.length}', style: head),
              Text(s('colTier'), style: head),
              Text(s('colRegion'), style: head),
              Text(s('colRoutes'), style: head),
              Text(s('colLatency'), style: head),
            ], header: true),
          ),
          Expanded(
            child: ListView.builder(
              itemCount: nodes.length,
              itemExtent: (stacked ? 56 : Tokens.tableRowHeight) * scale,
              itemBuilder: (context, index) {
                final node = nodes[index];
                final isCurrent = node.id == current;
                final isSelected = node.id == selected;
                return Pressable(
                  key: ValueKey(node.id),
                  radius: 0,
                  selected: isSelected,
                  label: nodeTitle(node),
                  onPress: () => onSelect(node.id),
                  onDoublePress: () => app.selectNode(node.id),
                  builder: (context, hovered) => AnimatedContainer(
                    duration: Tokens.motion(context, Tokens.motionFast),
                    curve: Tokens.motionFastCurve,
                    padding: padding,
                    decoration: BoxDecoration(
                      color: isSelected
                          ? t.accentSoft
                          : (hovered ? t.sunk : null),
                      border: Border(
                        top: index == 0
                            ? BorderSide.none
                            : BorderSide(color: t.hair),
                        left: isSelected
                            ? BorderSide(color: t.accent, width: 3)
                            : BorderSide.none,
                      ),
                    ),
                    child: cells([
                      AnimatedOpacity(
                        opacity: isCurrent ? 1 : 0,
                        duration: Tokens.motion(context, Tokens.motionBase),
                        curve: Tokens.motionCurve,
                        child: Text(
                          '✓',
                          style: t.bodyStrong.copyWith(
                            color: t.accent,
                            fontSize: 13,
                          ),
                        ),
                      ),
                      Row(
                        children: [
                          Flag(countryCode: node.exitCountryCode),
                          const SizedBox(width: 10),
                          Flexible(
                            child: NodeIdentity(node: node, strong: isCurrent),
                          ),
                        ],
                      ),
                      NodeInfoTag(node: node, type: false),
                      Text(
                        node.exitRegion ?? '',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: t.body.copyWith(fontSize: 13, color: t.t2),
                      ),
                      Text(
                        linesText(node),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: t.monoText(12, color: t.t2),
                      ),
                      _NodeLatencyCell(latency: app.latency, nodeId: node.id),
                    ]),
                  ),
                );
              },
            ),
          ),
        ],
      ),
    );
  }
}

class _NodeLatencyCell extends StatefulWidget {
  const _NodeLatencyCell({required this.latency, required this.nodeId});

  final ValueNotifier<Map<String, Latency>> latency;
  final String nodeId;

  @override
  State<_NodeLatencyCell> createState() => _NodeLatencyCellState();
}

class _NodeLatencyCellState extends State<_NodeLatencyCell> {
  Latency? _current;

  @override
  void initState() {
    super.initState();
    _current = widget.latency.value[widget.nodeId];
    widget.latency.addListener(_onChanged);
  }

  @override
  void didUpdateWidget(_NodeLatencyCell oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.latency != widget.latency) {
      oldWidget.latency.removeListener(_onChanged);
      widget.latency.addListener(_onChanged);
    }
    if (oldWidget.latency != widget.latency ||
        oldWidget.nodeId != widget.nodeId) {
      _current = widget.latency.value[widget.nodeId];
    }
  }

  @override
  void dispose() {
    widget.latency.removeListener(_onChanged);
    super.dispose();
  }

  void _onChanged() {
    final next = widget.latency.value[widget.nodeId];
    if (_sameLatency(next, _current)) return;
    setState(() => _current = next);
  }

  static bool _sameLatency(Latency? a, Latency? b) =>
      identical(a, b) || (a is LatencyMs && b is LatencyMs && a.ms == b.ms);

  @override
  Widget build(BuildContext context) => LatencyPill(latency: _current);
}

/// The entry tier tag (20 high, 11/600): optimised entries teal, the rest
/// (专线) accent.
class TierTag extends StatelessWidget {
  const TierTag({required this.label, required this.entryKey});

  final String? label;
  final String entryKey;

  @override
  Widget build(BuildContext context) {
    final text = label;
    if (text == null || text.isEmpty) return const SizedBox();
    final t = Tokens.of(context);
    final teal = entryKey.contains('optim');
    final color = teal ? Tokens.tierOptimized : t.accent;
    return Align(
      alignment: Alignment.centerLeft,
      child: Container(
        height: 20,
        padding: const EdgeInsets.symmetric(horizontal: 7),
        alignment: Alignment.center,
        decoration: BoxDecoration(
          color: teal
              ? Tokens.tierOptimized.withValues(alpha: 0.10)
              : t.accentSoft,
          borderRadius: BorderRadius.circular(5),
        ),
        child: Text(
          text,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: t.label.copyWith(color: color),
        ),
      ),
    );
  }
}

/// The footer card (40 high): the selected node's local proxy and its copy
/// buttons (the addresses carry the credentials); otherwise the node count
/// and testing note.
class _Footer extends StatelessWidget {
  const _Footer({
    required this.app,
    required this.node,
    required this.count,
    required this.testing,
  });

  final AppState app;
  final rust.UiNode? node;
  final int count;
  final bool testing;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    return Padding(
      padding: const EdgeInsets.fromLTRB(
        Tokens.pageInset,
        12,
        Tokens.pageInset,
        16,
      ),
      child: Container(
        height: 40,
        padding: const EdgeInsets.fromLTRB(14, 0, 6, 0),
        decoration: t.cardDecoration().copyWith(
          borderRadius: BorderRadius.circular(10),
        ),
        child: ValueListenableBuilder(
          valueListenable: app.proxies,
          builder: (context, proxies, _) {
            final proxy = proxies[node?.id];
            final selected = node;
            return Row(
              children: [
                if (selected != null && proxy != null) ...[
                  // All the room the buttons leave: the node's name is the
                  // only text that can get long.
                  Expanded(
                    child: Text(
                      s('nodeProxyT', {'n': nodeTitle(selected)}),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: t.note.copyWith(
                        color: t.t1,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                  ),
                  const SizedBox(width: 12),
                ] else ...[
                  Text(
                    [
                      s('nodeCount', {'n': '$count'}),
                      if (testing) s('testing'),
                    ].join(' · '),
                    style: t.note.copyWith(color: t.t2),
                  ),
                  const Spacer(),
                ],
                if (proxy != null) ...[
                  CopyButton(
                    text: ProxyRows.url(proxy, 'http'),
                    label: s('copyHttpShort'),
                    kind: ButtonKind.soft,
                    height: 26,
                  ),
                  const SizedBox(width: 6),
                  CopyButton(
                    text: ProxyRows.url(proxy, 'socks5h'),
                    label: s('copySocksShort'),
                    kind: ButtonKind.soft,
                    height: 26,
                  ),
                ],
              ],
            );
          },
        ),
      ),
    );
  }
}
