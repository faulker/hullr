# Re-record from the project root: cargo build && vhs docs/images/demo.tape
# Only shows --help output, so no containers are started.
Output docs/images/demo.gif
Set Shell "bash"
Set FontSize 16
Set Width 1000
Set Height 520
Set Padding 24
Set Theme "Catppuccin Mocha"
Set TypingSpeed 45ms

Hide
Type "source docs/images/demo-setup.sh && PS1='$ ' && clear" Enter
Sleep 1s
Show

Type "hullr --help | sed -n '4,16p'" Sleep 400ms Enter
Sleep 3s
Type "clear" Enter
Type "hullr compose --help | head -16" Sleep 400ms Enter
Sleep 3s
