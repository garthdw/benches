---
title: Projects and tabs
description: How Benches groups terminals into projects, tabs, drawer processes, split panes and windows.
page_type: concept
weight: 20
---

# Projects and tabs

A project is a folder with its own terminals. The sidebar lists your projects, and the tab strip shows the tabs of the selected one. Selecting another project brings back its tabs as you left them.

## Projects

To open a folder as a project, press `⌘N`, or find it in the [command centre](command-centre.md#open-a-folder). A new project opens the tabs that the [`tabs`](configuration.md#shell-and-tabs) setting lists. Without the setting, it opens a shell, after a `claude` tab if you have Claude Code.

To move a project and its tabs to another folder, type `m` and the folder in the [command centre](command-centre.md#move-a-tab-or-project-to-a-folder) and press `⌘↵`, or choose **Change project folder…** there.

Press `⌘B` to hide or show the sidebar, and drag its edge to make it wider or narrower. To select a project by its place in the sidebar, hold `⌃` to number the projects, then press a digit.

To close a project, point to it in the sidebar and click its **×**, or click it with the middle button. When programs are running in the project, Benches asks first.

Benches saves your projects when it quits, with each tab's command, and each shell's folder. On the next launch, a project's tabs start when you first select it. Benches leaves out a project whose folder no longer exists.

## Tabs

Each tab runs one process: your shell, or the command that the `tabs` setting gives it. Press `⌘T` for a new shell, and `⌘W` to close a tab. To close any tab with the mouse, point to it and click its **×**, click it with the middle button, or right-click it and choose **Close tab**. When a program is running in the tab, Benches asks first. The tab on the right of the closed one shows next, or the one on its left with the [`window-close-tab-focus`](configuration.md#terminal) setting.

To undo closing a tab, press `⇧⌘T` within five seconds. The tab comes back where it was, with its process still running. The [`undo-timeout`](configuration.md#terminal) setting changes how long you have.

To select a tab by its place, hold `⌘` to number the tabs, then press a digit. `⇧⌘[` and `⇧⌘]` select the previous and next tab.

To read a title that is cut short, point to it.

When the tabs don't fit across the window, the tab strip scrolls. Turn the mouse wheel over it, or swipe sideways, to see the other tabs. Selecting a tab brings it into view. A dot at the edge of the strip points to a tab out of view that wants your attention. The sidebar and the drawer's bar scroll in the same way.

A tab that you aren't looking at keeps running, but costs nothing to draw. When a command finishes in it, the tab can [show a mark or a notification](in-the-terminal.md#notifications).

To move a tab to another project, type `m` and the project's folder in the [command centre](command-centre.md#move-a-tab-or-project-to-a-folder), or drag the tab onto that project in the sidebar. When its shell is in a folder that has no open project, a dashed **New project** zone shows below the projects while you drag. Drop the tab there to open that folder as a project with the tab in it. The tab's program keeps running. A project closes when its last tab leaves, and its drawer processes and panels go with that tab.

## The drawer

The drawer slides up from the bottom of the window for side processes, such as a dev server, that you want near your tabs without giving them a tab. Press `⌘J` to open or close it.

To start a process in the drawer, hold `⌘` while you pick a `!` command in the [command centre](command-centre.md#run-a-command). When Benches starts again, drawer processes stay stopped until you restart them.

## Split panes

To show two tabs side by side, drag one onto an edge of the terminal. The tab that you click, or move to with the tab shortcuts, has the focus, and a top border marks it.

- To resize the panes, drag the divider between them.
- To move a pane, drag the grip that shows near the top of the pane.
- To take a pane out of the split, drag its grip onto the tab strip.

## Panels

A [plugin](plugins/_index.md) can add panels, such as a list of changed files, which show in a dock at the right of the window. To open or close one, choose its **Toggle** command in the [command centre](command-centre.md). Each project has its own panels, which close with it and move with it to another window.

When a project has several panels open, the dock shows one at a time, with a tab for each. To make the dock wider or narrower, drag its left edge.

Press `⌘L` to give the first panel the keys, again for each next panel, and then to go back to the terminal. In a panel, `↑` and `↓` select a row, `↵` presses it, and `Esc` goes back to the terminal.

If the plugin stops, its panels keep what they last showed. To start the plugin again, click **Reopen**.

Benches saves the width of the dock when it quits, but not which panels were open.

## Windows

To move a project into a window of its own, drag it out of the sidebar, or choose **Move project to new window** in the command centre. Drag a tab out of the window, or choose **Move tab to new window**, to do the same with one tab.

Drag tabs and projects between windows to move them, and within a window to reorder them. A tab dropped on another window's tab strip or terminal joins the project that shows there. In another window's sidebar, it [goes to a project](#tabs) as it does in its own.

Closing a window that you moved projects into moves its projects back to the main window, as does **Merge window into main**. Closing the main window quits Benches. Benches saves the projects of every window, but brings them all back in the main window.
