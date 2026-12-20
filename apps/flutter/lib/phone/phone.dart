// The phone layout (#448 step 5, to the canvas's phone boards in #535): on
// phones and tablets, and below Tokens.phoneBreakpoint wide elsewhere.
// Three tabs at the bottom (概览 · 节点 · 我的) on a translucent bar, each
// page under a top bar (the brand on 概览, a large title on the others),
// the bell on 概览 and 我的. Messages, logs and choices are pushed full
// screen with a back control. Signed out: the phone sign-in.

import '../icons.dart';

import 'dart:async';

import 'dart:ui' show ImageFilter;

import 'package:flutter/foundation.dart'
    show defaultTargetPlatform, TargetPlatform, ValueListenable;
import 'package:flutter/cupertino.dart' show CupertinoPageRoute;
import 'package:flutter/widgets.dart';
import 'package:forui/forui.dart';

import '../app_state.dart';
import '../pages/logs.dart';
import 'messages.dart';
import '../sample.dart' show samplePage;
import '../src/rust/api.dart' as rust;
import '../strings.dart';
import '../theme.dart';
import '../widgets.dart';
import 'me.dart';
import 'nodes.dart';
import 'native_chrome.dart';
import 'overview.dart';
import 'sign_in.dart';

enum _Tab { overview, nodes, me }

class PhoneShell extends StatefulWidget {
  const PhoneShell({super.key, required this.app});

  final AppState app;

  @override
  State<PhoneShell> createState() => _PhoneShellState();
}

class _PhoneShellState extends State<PhoneShell> {
  // The screenshot mode's page (sample.dart): 节点, or 我的 for settings.
  _Tab _tab = switch (samplePage) {
    'nodes' => _Tab.nodes,
    'settings' => _Tab.me,
    _ => _Tab.overview,
  };

  @override
  void initState() {
    super.initState();
    widget.app.pageRequests.addListener(_showRequested);
    // The screenshot mode's pushed pages: the messages, the logs.
    if (samplePage case 'messages' || 'logs') {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        if (samplePage == 'messages') return openMessages(context, widget.app);
        final title = S.current('logs');
        unawaited(
          pushPhonePage<void>(
            context,
            PhoneScaffold(title: title, back: true, child: const LogsPage()),
          ),
        );
      });
    }
  }

  @override
  void dispose() {
    widget.app.pageRequests.removeListener(_showRequested);
    super.dispose();
  }

  /// A notification click (the messages) or a settings request (我的).
  /// Signed out the sign-in stays.
  void _showRequested() {
    final request = widget.app.pageRequests.value;
    if (request == null ||
        widget.app.snapshot.value.auth != rust.UiAuth.signedIn)
      return;
    switch (request.page) {
      case WindowPage.messages:
        openMessages(context, widget.app);
      case WindowPage.settings:
        setState(() => _tab = _Tab.me);
    }
  }

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: widget.app.snapshot,
    builder: (context, snapshot, _) {
      final app = widget.app;
      if (snapshot.auth == rust.UiAuth.restoring)
        return const RestoringSession();
      if (snapshot.auth != rust.UiAuth.signedIn) {
        return MediaQuery.withClampedTextScaling(
          maxScaleFactor: Tokens.phoneTextMax,
          child: PhoneSignIn(app: app),
        );
      }
      final s = S.current;
      final session = app.messages.session.value;
      final bell = PhoneBell(
        unread: snapshot.unread,
        onPress: () {
          if (session == app.messages.session.value) openMessages(context, app);
        },
      );
      final page = switch (_tab) {
        _Tab.overview => PhoneOverview(
          app: app,
          bell: bell,
          onNodes: () => setState(() => _tab = _Tab.nodes),
        ),
        // A replacement account can arrive without an intervening sign-in
        // screen. Keep search text and region filters within this session.
        _Tab.nodes => PhoneNodes(key: ValueKey(session), app: app),
        _Tab.me => PhoneScaffold(
          title: s('me'),
          trailing: bell,
          child: PhoneMe(app: app),
        ),
      };
      final media = MediaQuery.of(context);
      return MediaQuery.withClampedTextScaling(
        maxScaleFactor: Tokens.phoneTextMax,
        child: Stack(
          children: [
            // The pages scroll under the translucent tab bar: their bottom
            // padding includes it.
            Positioned.fill(
              child: MediaQuery(
                data: media.copyWith(
                  padding: media.padding.copyWith(
                    bottom: media.padding.bottom + Tokens.phoneTabBar,
                  ),
                ),
                // The cap inside: this MediaQuery is built from the one above.
                child: MediaQuery.withClampedTextScaling(
                  maxScaleFactor: Tokens.phoneTextMax,
                  child: _TabSwitch(tab: _tab, child: page),
                ),
              ),
            ),
            Positioned(
              left: 0,
              right: 0,
              bottom: 0,
              child: MediaQuery.withNoTextScaling(
                child: _TabBar(
                  tab: _tab,
                  onTab: (tab) => setState(() => _tab = tab),
                ),
              ),
            ),
          ],
        ),
      );
    },
  );
}

/// A tab's page coming in (the motion board, #535): it fades in rising
/// [Tokens.pageRise] over [Tokens.motionPage]; the page it replaces fades
/// out over [Tokens.motionFast].
class _TabSwitch extends StatelessWidget {
  const _TabSwitch({required this.tab, required this.child});

  final _Tab tab;
  final Widget child;

  @override
  Widget build(BuildContext context) => AnimatedSwitcher(
    duration: Tokens.motion(context, Tokens.motionPage),
    reverseDuration: Tokens.motion(context, Tokens.motionFast),
    switchInCurve: Tokens.motionCurve,
    switchOutCurve: Tokens.motionFastCurve,
    layoutBuilder: (current, previous) =>
        Stack(fit: StackFit.expand, children: [...previous, ?current]),
    transitionBuilder: (child, animation) => FadeTransition(
      opacity: animation,
      child: AnimatedBuilder(
        animation: animation,
        builder: (context, child) => Transform.translate(
          offset: Offset(0, Tokens.pageRise * (1 - animation.value)),
          child: child,
        ),
        child: child,
      ),
    ),
    child: KeyedSubtree(key: ValueKey(tab), child: child),
  );
}

/// The tab bar: 50 plus the safe area, translucent over a blur with a
/// 0.5 px line on top (the canvas's phone boards). Icons 24, the selected
/// one filled and in the accent colour, labels 11.
class _TabBar extends StatelessWidget {
  const _TabBar({required this.tab, required this.onTab});

  final _Tab tab;
  final ValueChanged<_Tab> onTab;

  @override
  Widget build(BuildContext context) => RouteChrome(builder: _buildChrome);

  Widget _buildChrome(BuildContext context, bool settled) {
    final t = Tokens.of(context);
    final s = S.current;
    final bottom = MediaQuery.paddingOf(context).bottom;
    if (NativeChrome.enabled) {
      return SizedBox(
        height: Tokens.phoneTabBar + bottom,
        child: NativeChromeView(
          kind: 'tabs',
          frozen: !settled,
          placeholder: _TransitionTabs(selected: tab.index, bottom: bottom),
          configuration: {
            'labels': [s('overview'), s('nodes'), s('me')],
            'selected': tab.index,
            'dark': t.brightness == Brightness.dark,
            'accent': t.accent.toARGB32(),
          },
          onAction: (action) {
            if (!action.startsWith('tab:')) return;
            final index = int.tryParse(action.substring(4));
            if (index != null && index >= 0 && index < _Tab.values.length)
              onTab(_Tab.values[index]);
          },
        ),
      );
    }
    Widget item(_Tab value, String label) {
      final on = value == tab;
      final color = on ? t.accent : t.t3;
      return Expanded(
        child: Pressable(
          key: ValueKey('tab-${value.name}'),
          onPress: () => onTab(value),
          selected: on,
          label: label,
          radius: 0,
          builder: (context, _) => Column(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              // Outline and filled cross-fade as the tab is chosen.
              AnimatedSwitcher(
                duration: Tokens.motion(context, Tokens.motionFast),
                child: TabIcon(
                  key: ValueKey(on),
                  tab: value.name,
                  filled: on,
                  color: color,
                  size: 24,
                ),
              ),
              const SizedBox(height: 3),
              Text(
                label,
                style: t.label.copyWith(
                  color: color,
                  fontWeight: on ? FontWeight.w600 : FontWeight.w500,
                ),
              ),
            ],
          ),
        ),
      );
    }

    return ClipRect(
      child: BackdropFilter(
        // The canvas's blur(24px): a deviation of 24.
        filter: ImageFilter.blur(sigmaX: 24, sigmaY: 24),
        child: Container(
          height: Tokens.phoneTabBar + bottom,
          padding: EdgeInsets.only(bottom: bottom, left: 8, right: 8),
          decoration: BoxDecoration(
            color: t.phoneBarFill,
            border: Border(top: BorderSide(color: t.phoneBarLine, width: 0.5)),
          ),
          child: Row(
            children: [
              item(_Tab.overview, s('overview')),
              item(_Tab.nodes, s('nodes')),
              item(_Tab.me, s('me')),
            ],
          ),
        ),
      ),
    );
  }
}

/// The tab icons of the canvas (shield, globe, person): 2 px outlines, or
/// filled for the selected tab (Lucide has no filled icons).
class TabIcon extends StatelessWidget {
  const TabIcon({
    super.key,
    required this.tab,
    required this.filled,
    required this.color,
    this.size = 24,
  });
  final String tab;
  final bool filled;
  final Color color;
  final double size;
  @override
  Widget build(BuildContext context) {
    final icon = switch (tab) {
      'overview' => AppIcons.shield,
      'nodes' => AppIcons.globe,
      _ => AppIcons.user,
    };
    return Icon(filled ? filledIcon(icon) : icon, color: color, size: size);
  }
}

/// A page under the top bar (56 plus the safe area): the large title (28)
/// on the left, or with [brand] the mark and 「PPVPN」 (the overview);
/// [trailing] on the right (the bell, the nodes page's tools); with [back]
/// a pushed page's back control and a 17 title instead. [background]
/// paints under the bar and the page (the overview's status tint).
class PhoneScaffold extends StatelessWidget {
  const PhoneScaffold({
    super.key,
    required this.title,
    required this.child,
    this.trailing,
    this.back = false,
    this.brand = false,
    this.background,
    this.nativeActions,
  });

  final String title;
  final Widget child;
  final Widget? trailing;
  final bool back;
  final bool brand;
  final Decoration? background;
  final List<NativeChromeAction>? nativeActions;

  @override
  Widget build(BuildContext context) => RouteChrome(builder: _buildChrome);

  Widget _buildChrome(BuildContext context, bool settled) {
    final t = Tokens.of(context);
    final top = MediaQuery.paddingOf(context).top;
    final bell = trailing is PhoneBell ? trailing as PhoneBell : null;
    final supportsActions =
        trailing == null || bell != null || nativeActions != null;
    if (NativeChrome.enabled && supportsActions) {
      final s = S.current;
      final actions =
          nativeActions ??
          [
            if (bell != null)
              NativeChromeAction(
                id: 'messages',
                label: bell.unread > 0
                    ? '${s('messages')}, ${s('unreadN', {'n': '${bell.unread}'})}'
                    : s('messages'),
                symbol: 'bell',
                badge: bell.unread,
                onPress: bell.onPress,
              ),
          ];
      final large = !back && !brand;
      return AnimatedContainer(
        duration: Tokens.motion(context, Tokens.motionBase),
        curve: Tokens.motionCurve,
        decoration: background ?? BoxDecoration(color: t.bg),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SizedBox(
              height: top + (large ? 96 : 44),
              child: NativeChromeView(
                kind: 'navigation',
                // Keep one native bar throughout the route transition.
                frozen: false,
                configuration: {
                  'title': brand ? s('app') : title,
                  'back': back,
                  'backLabel': s('back'),
                  'largeTitle': large,
                  'topInset': top,
                  'dark': t.brightness == Brightness.dark,
                  'accent': t.accent.toARGB32(),
                  'actions': [
                    for (final action in actions) action.configuration,
                  ],
                },
                onAction: (id) {
                  if (id == 'back') {
                    unawaited(Navigator.of(context).maybePop());
                    return;
                  }
                  for (final action in actions) {
                    if (action.id == id && action.enabled) {
                      action.onPress();
                      return;
                    }
                  }
                },
              ),
            ),
            Expanded(
              child: MediaQuery.removePadding(
                context: context,
                removeTop: true,
                child: child,
              ),
            ),
          ],
        ),
      );
    }
    final Widget heading = brand
        ? Row(
            children: [
              const BrandMark(size: 28),
              const SizedBox(width: 10),
              Flexible(
                child: Text(
                  S.current('app'),
                  maxLines: 1,
                  style: t.phoneTitle.copyWith(fontSize: 20, height: 26 / 20),
                ),
              ),
            ],
          )
        : Text(
            title,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: back
                ? t.phoneBodyStrong.copyWith(fontSize: 17)
                : t.phoneTitle,
          );
    // The overview's tint follows the status (#535).
    return AnimatedContainer(
      duration: Tokens.motion(context, Tokens.motionBase),
      curve: Tokens.motionCurve,
      decoration: background ?? BoxDecoration(color: t.bg),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            height:
                top +
                (NativeChrome.enabled && supportsActions
                    ? (back || brand ? 44 : 96)
                    : Tokens.phoneTopBar),
            padding: EdgeInsets.fromLTRB(
              back ? 4 : Tokens.phoneBarStart,
              top,
              Tokens.phoneBarEnd,
              0,
            ),
            child: MediaQuery.withClampedTextScaling(
              maxScaleFactor: Tokens.phoneChromeTextMax,
              child: Row(
                children: [
                  if (back) const PhoneBack(),
                  Expanded(
                    child: Semantics(
                      header: true,
                      label: brand ? title : null,
                      child: heading,
                    ),
                  ),
                  if (trailing case final trailing?) ...[
                    const SizedBox(width: 8),
                    trailing,
                  ],
                ],
              ),
            ),
          ),
          Expanded(
            child: MediaQuery.removePadding(
              context: context,
              removeTop: true,
              child: child,
            ),
          ),
        ],
      ),
    );
  }
}

class _TransitionTabs extends StatelessWidget {
  const _TransitionTabs({required this.selected, required this.bottom});
  final int selected;
  final double bottom;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    return Align(
      alignment: Alignment.bottomCenter,
      child: Padding(
        padding: EdgeInsets.fromLTRB(16, 0, 16, bottom > 20 ? bottom - 12 : 8),
        child: Container(
          width: 280,
          height: 62,
          padding: const EdgeInsets.all(4),
          decoration: BoxDecoration(
            color: t.phoneBarFill,
            borderRadius: BorderRadius.circular(32),
            border: Border.all(color: t.hair),
          ),
          child: Row(
            children: [
              for (final (index, name, label) in [
                (0, 'overview', s('overview')),
                (1, 'nodes', s('nodes')),
                (2, 'me', s('me')),
              ])
                Expanded(
                  child: Container(
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(28),
                      color: selected == index
                          ? t.t1.withValues(alpha: .06)
                          : null,
                    ),
                    child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      children: [
                        TabIcon(
                          tab: name,
                          filled: selected == index,
                          color: selected == index ? t.accent : t.t1,
                          size: 24,
                        ),
                        const SizedBox(height: 3),
                        Text(
                          label,
                          maxLines: 1,
                          style: TextStyle(
                            fontFamily: '.SF Pro Text',
                            fontSize: 10,
                            fontWeight: FontWeight.w500,
                            color: selected == index ? t.accent : t.t1,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The scroll padding of a phone page: the page padding, and at the bottom
/// the safe area (with the tab bar, PhoneShell) as well.
EdgeInsets phoneScrollPadding(BuildContext context) => EdgeInsets.fromLTRB(
  Tokens.phonePadding,
  4,
  Tokens.phonePadding,
  Tokens.phonePadding + MediaQuery.paddingOf(context).bottom,
);

/// A pushed page's back control (44, the chevron in the accent colour).
class PhoneBack extends StatelessWidget {
  const PhoneBack({super.key});

  @override
  Widget build(BuildContext context) => Pressable(
    key: const ValueKey('back'),
    onPress: () => unawaited(Navigator.of(context).maybePop()),
    label: S.current('back'),
    builder: (context, _) => SizedBox(
      width: Tokens.phoneControl,
      height: Tokens.phoneControl,
      child: Icon(
        AppIcons.chevronLeft,
        size: 24,
        color: Tokens.of(context).accent,
      ),
    ),
  );
}

/// Messages: a round 44 button (translucent fill, hair ring) with the
/// unread badge on its top right (18 high, none at 0, 「99+」 beyond 99).
class PhoneBell extends StatelessWidget {
  const PhoneBell({super.key, required this.unread, required this.onPress});

  final int unread;
  final VoidCallback onPress;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    return Pressable(
      key: const ValueKey('bell'),
      onPress: onPress,
      label: unread > 0
          ? '${s('messages')}, ${s('unreadN', {'n': '$unread'})}'
          : s('messages'),
      radius: Tokens.phoneControl / 2,
      builder: (context, _) => Container(
        width: Tokens.phoneControl,
        height: Tokens.phoneControl,
        decoration: BoxDecoration(
          color: t.phoneRoundFill,
          shape: BoxShape.circle,
          border: Border.all(color: t.hair),
        ),
        child: Stack(
          clipBehavior: Clip.none,
          children: [
            Center(child: Icon(AppIcons.bell, size: 22, color: t.t1)),
            if (unread > 0)
              Positioned(
                top: 3,
                right: 2,
                child: Container(
                  constraints: const BoxConstraints(minWidth: 18),
                  height: 18,
                  padding: const EdgeInsets.symmetric(horizontal: 5),
                  alignment: Alignment.center,
                  decoration: BoxDecoration(
                    color: t.bad,
                    borderRadius: BorderRadius.circular(9),
                    boxShadow: [BoxShadow(color: t.bg, spreadRadius: 2)],
                  ),
                  child: Text(
                    unread > 99 ? '99+' : '$unread',
                    style: t.label.copyWith(
                      height: 18 / 11,
                      fontWeight: FontWeight.w700,
                      color: t.onBad,
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

/// The phone keeps iOS gestures and edge shadow without dimming the exposed
/// route with a rectangular modal barrier during push/pop or a cancelled swipe.
class _PhonePageRoute<T> extends CupertinoPageRoute<T> {
  _PhonePageRoute({required super.builder}) : super(allowSnapshotting: false);

  @override
  Color? get barrierColor => null;
}

/// Pushes [page] full screen. iOS: the platform's page route, which also
/// goes back with a swipe from the screen's left edge (#535). Elsewhere it
/// slides in from the end over [Tokens.motionPage]. Routes sit beside the
/// app's home, so the page gets forui's theme and the body text style here.
Future<T?> pushPhonePage<T>(
  BuildContext context,
  Widget page, {
  ValueListenable<int>? session,
}) => _pushPhoneRoute<T>(
  Navigator.of(context),
  _phoneRoute<T>(context, page, session: session),
  session: session,
);

PageRoute<T> _phoneRoute<T>(
  BuildContext context,
  Widget page, {
  ValueListenable<int>? session,
}) {
  final openedIn = session?.value;
  Widget themed(BuildContext context) {
    final t = Tokens.of(context);
    final content = FTheme(
      data: t.forui,
      child: DefaultTextStyle(style: t.body, child: page),
    );
    if (session == null) return content;
    // A popped route can still paint while animating out.
    return ValueListenableBuilder(
      valueListenable: session,
      child: content,
      builder: (_, current, child) => current == openedIn ? child! : const SizedBox.shrink(),
    );
  }

  if (defaultTargetPlatform == TargetPlatform.iOS) {
    return _PhonePageRoute<T>(builder: themed);
  }
  return PageRouteBuilder<T>(
    transitionDuration: Tokens.motion(context, Tokens.motionPage),
    reverseTransitionDuration: Tokens.motion(context, Tokens.motionFast),
    pageBuilder: (context, _, _) => themed(context),
    transitionsBuilder: (context, animation, _, child) => SlideTransition(
      position: animation.drive(
        Tween(
          begin: const Offset(1, 0),
          end: Offset.zero,
        ).chain(CurveTween(curve: Tokens.motionCurve)),
      ),
      child: child,
    ),
  );
}

Future<T?> _pushPhoneRoute<T>(
  NavigatorState navigator,
  PageRoute<T> route, {
  ValueListenable<int>? session,
}) {
  final openedIn = session?.value;
  final result = navigator.push<T>(route);
  if (session == null) return result;

  // The list and detail live above PhoneShell. Let Cupertino finish any
  // interactive pop first: disposing its controller during a cancelled
  // swipe would leave the navigator waiting for the gesture to end.
  final gesture = navigator.userGestureInProgressNotifier;
  void dismiss() {
    if (session.value == openedIn || gesture.value) return;
    scheduleMicrotask(() {
      if (route.isActive && !gesture.value) navigator.removeRoute(route);
    });
  }

  session.addListener(dismiss);
  gesture.addListener(dismiss);
  return result.whenComplete(() {
    session.removeListener(dismiss);
    gesture.removeListener(dismiss);
  });
}

/// Pushes the choices of a row: one 50 row each, the current one checked;
/// a press sets it and goes back.
void pushPhoneChoice<T>(
  BuildContext context, {
  required String title,
  required List<(T, String)> options,
  required T value,
  required ValueChanged<T> onChanged,
}) => unawaited(
  pushPhonePage<void>(
    context,
    PhoneScaffold(
      title: title,
      back: true,
      child: Builder(
        builder: (context) {
          final t = Tokens.of(context);
          return ListView(
            padding: phoneScrollPadding(context),
            children: [
              PhoneCard(
                children: [
                  for (final (option, text) in options)
                    Pressable(
                      radius: 0,
                      selected: option == value,
                      label: text,
                      onPress: () {
                        onChanged(option);
                        unawaited(Navigator.of(context).maybePop());
                      },
                      builder: (context, pressed) => Container(
                        color: pressed ? t.phonePress : null,
                        constraints: const BoxConstraints(
                          minHeight: Tokens.phoneRow,
                        ),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 16,
                          vertical: 8,
                        ),
                        child: Row(
                          children: [
                            Expanded(child: Text(text, style: t.phoneRowTitle)),
                            if (option == value)
                              Icon(AppIcons.check, size: 18, color: t.accent),
                          ],
                        ),
                      ),
                    ),
                ],
              ),
            ],
          );
        },
      ),
    ),
  ),
);

/// A phone card (radius 16, the hair outline, two soft shadows) holding
/// [children] as rows with 0.5 px separators, inset by [inset] (past the
/// rows' icon or flag).
class PhoneCard extends StatelessWidget {
  const PhoneCard({
    super.key,
    required this.children,
    this.inset = 0,
    this.decoration,
  });

  final List<Widget> children;
  final double inset;

  /// Instead of the plain card's (the current node's highlighted card).
  final Decoration? decoration;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    return Container(
      clipBehavior: Clip.antiAlias,
      decoration: decoration ?? t.phoneCardDecoration(),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          for (final (i, row) in children.indexed) ...[
            if (i > 0)
              Padding(
                padding: EdgeInsetsDirectional.only(start: inset),
                child: Container(height: 0.5, color: t.phoneSeparator),
              ),
            row,
          ],
        ],
      ),
    );
  }
}

/// A group's caption above its card: 13 · 600 in t2, [trailing] (「在网页中
/// 打开」) on the right in t3.
class PhoneCaption extends StatelessWidget {
  const PhoneCaption({super.key, required this.text, this.trailing});

  final String text;
  final String? trailing;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(4, 18, 4, 8),
      child: Row(
        children: [
          Expanded(
            child: Semantics(
              header: true,
              child: Text(
                text,
                style: t.phoneNote.copyWith(
                  fontWeight: FontWeight.w600,
                  color: t.t2,
                ),
              ),
            ),
          ),
          if (trailing case final trailing?)
            Text(
              trailing,
              style: t.phoneNote.copyWith(fontSize: 12, color: t.t3),
            ),
        ],
      ),
    );
  }
}

/// A row's icon tile on the phone: the accent icon on accent-soft, 28
/// (radius 8, the overview) or 32 (radius 9, 我的).
class PhoneTile extends StatelessWidget {
  const PhoneTile({super.key, required this.icon, this.size = 32});

  final IconData icon;
  final double size;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        color: t.accentSoft,
        borderRadius: BorderRadius.circular(size < 30 ? 8 : 9),
      ),
      child: Icon(icon, size: 16, color: t.accent),
    );
  }
}

/// One message page per navigator: notification taps reuse its listener
/// instead of opening the detail underneath a second, empty inbox page.
final _messageRoutes = Expando<({PageRoute<void> route, int session})>();

void openMessages(BuildContext context, AppState app) {
  final navigator = Navigator.of(context);
  // Session retirement defers route removal through a microtask or a swipe.
  // A new notification must not reuse the still-active retiring listener.
  final session = app.messages.session.value;
  final existing = _messageRoutes[navigator];
  if (existing != null && existing.session != session) {
    // Let the old page detach its view listener before a new one reloads.
    unawaited(WidgetsBinding.instance.endOfFrame.then((_) {
      if (context.mounted && session == app.messages.session.value) {
        if (identical(_messageRoutes[navigator]?.route, existing.route)) _messageRoutes[navigator] = null;
        openMessages(context, app);
      }
    }));
    return;
  }
  if (existing != null && existing.route.isActive) {
    navigator.popUntil((route) => identical(route, existing.route));
    return;
  }
  final route = _phoneRoute<void>(
    context,
    PhoneScaffold(
      title: S.current('msgCenter'),
      back: true,
      child: PhoneMessagesPage(app: app),
    ),
    session: app.messages.session,
  );
  _messageRoutes[navigator] = (route: route, session: session);
  unawaited(
    _pushPhoneRoute<void>(navigator, route, session: app.messages.session).then((_) {
      if (identical(_messageRoutes[navigator]?.route, route)) _messageRoutes[navigator] = null;
    }),
  );
}
