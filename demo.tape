# Run ./generateDemo.sh to stage the loopback GitHub fixture.
Output demo.gif

Set Shell "bash"
Set FontFamily "FiraCode Nerd Font Mono, Menlo, monospace"
Set FontSize 23
Set Width 1080
Set Height 730
Set Padding 32
Set Theme "Catppuccin Mocha"
Set TypingSpeed 50ms
Set Framerate 20
Set CursorBlink false

Hide
Type@1ms "exec ./fixture --ignored --exact workflow_tests::demo --nocapture"
Enter
Wait+Line /^> *$/
Show

Type "ghsync capture acme/reference"
Sleep 400ms
Enter
Wait+Screen /Captured acme.reference to ghsync.yaml/
Sleep 1500ms

Type "ghsync validate"
Sleep 400ms
Enter
Wait+Screen /Valid policy: ghsync.yaml/
Sleep 1s

Type "ghsync plan acme/api acme/sdk"
Sleep 400ms
Enter
Wait+Screen /merge\.deleteBranchAfterMerge: false -> true/
Sleep 3s

Type "ghsync apply acme/api acme/sdk"
Sleep 400ms
Enter
Wait /Apply these direct changes/
Sleep 1500ms
Type "y"
Sleep 400ms
Enter
Wait+Screen /acme.sdk \[verified\]/
Wait /to the saved targets in ghsync.yaml/
Sleep 2s
Type "y"
Sleep 400ms
Enter
Wait+Screen /Saved targets to ghsync.yaml/
Sleep 1500ms

Type "ghsync plan --check"
Sleep 400ms
Enter
Wait+Screen /No differences\./
Sleep 4s
Hide
Ctrl+D
