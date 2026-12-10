# GUI Issues

Issues with the initial pass of the Alchitry Labs GUI

* Project tree should be a tree with collapsable sections and right clickable items (rename, delete, etc)
    * Tree items should be left justified
* The last opened project should reopen automatically. If it fails to open for any reason, it should just result to no
  open project without showing errors.
* Hovering on a signal should show a tooltip that shows the line from where it was created with syntax highlighting.
* Enum values should be ctrl+clickable (not just the enum base name)
* Pin names in ACF files should not be ctrl+clickable. Only the port name should be (it already is)
* Errors and warnings should change the token color in the editor and line numbers should be colored to the worse level
  (red if the line has warnings and errors, yellow if it is only warnings, red if it is only errors)
* When the caret is next to a bracket (), [], {}, the matching pair should be highlighted
* Enable code folding in the editor
* Add code formatting shortcut (ctrl+alt+l) and option in right click menu (in editor)
* ACF files should highlight brackets as operators like Lucid files
    