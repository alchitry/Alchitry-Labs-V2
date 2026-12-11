# Issues

* Vivado builds with spaces in their paths fail. See how the current Alchitry Labs escapes paths for reference. https://github.com/alchitry/Alchitry-Labs-V2/blob/master/src/main/kotlin/com/alchitry/labs2/project/builders/VivadoBuilder.kt
* The tooltip for SystemVerilog ports should show their type (input, output, inout) even when they are declared twice (without type in the port list and internally with the type).
* Functions should have a tooltip giving a brief description of them and their arguments
    