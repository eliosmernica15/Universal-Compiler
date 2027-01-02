Module Calc
    Const Scale As Double = 2.5

    Function Add(a As Integer, b As Integer) As Integer
        Return a + b
    End Function

    Function Fib(n As Integer) As Integer
        Dim a As Integer = 0
        Dim b As Integer = 1
        Dim i As Integer = 0
        While i < n
            Dim following = a + b
            a = b
            b = following
            i += 1
        End While
        Return a
    End Function

    Function Area(w As Double, h As Double) As Double
        Return w * h * Scale
    End Function

    Function Classify(x As Integer) As Integer
        If x > 0 Then
            Return 1
        ElseIf x < 0 Then
            Return -1
        End If
        Return 0
    End Function

    Function SumTo(n As Integer) As Integer
        Dim t As Integer = 0
        Dim i As Integer = 0
        For i = 1 To n
            t += i
        Next
        Return t
    End Function

    Function Total(n As Integer) As Integer
        Dim sum As Integer = 0
        Dim i As Integer = 1
        While i <= n
            sum += i
            i += 1
        End While
        Return sum
    End Function

    Function Remainder(a As Integer, b As Integer) As Integer
        Return a Mod b
    End Function

    Function Run(start As Integer, delta As Integer) As Integer
        Return Add(Add(start, delta), delta)
    End Function

    Function IsBig(n As Integer) As Integer
        Return If(n > 100, 1, 0)
    End Function

    Function Greet(name As String) As String
        Return name
    End Function

    Function Shout(name As String) As String
        Return name & "!"
    End Function
End Module
