using System.Text.RegularExpressions;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Media;

namespace UnifiedConsole.Desktop.Helpers;

public static partial class MarkdownFlowHelper
{
    [GeneratedRegex(@"(`[^`]+`|\*\*[^*]+\*\*)")]
    private static partial Regex InlineTokenRegex();

    public static FlowDocument Render(string? markdown, bool isDark = true)
    {
        var fg = isDark ? Color.FromRgb(226, 229, 234) : Color.FromRgb(30, 32, 36);
        var muted = isDark ? Color.FromRgb(148, 155, 164) : Color.FromRgb(96, 102, 112);
        var codeBg = isDark ? Color.FromRgb(30, 31, 34) : Color.FromRgb(240, 242, 245);
        var accent = isDark ? Color.FromRgb(136, 153, 255) : Color.FromRgb(64, 84, 214);

        var doc = new FlowDocument
        {
            PagePadding = new Thickness(4),
            FontFamily = new FontFamily("Segoe UI, Microsoft YaHei UI"),
            FontSize = 13.5,
            Foreground = new SolidColorBrush(fg)
        };

        if (string.IsNullOrWhiteSpace(markdown))
        {
            doc.Blocks.Add(new Paragraph(new Run("(暂无内容)"))
            {
                Foreground = new SolidColorBrush(muted)
            });
            return doc;
        }

        var lines = markdown.Replace("\r\n", "\n").Split('\n');
        var inCode = false;
        var codeLines = new List<string>();
        List? currentList = null;

        void FlushList()
        {
            if (currentList is not null)
            {
                doc.Blocks.Add(currentList);
                currentList = null;
            }
        }

        foreach (var rawLine in lines)
        {
            var trimmed = rawLine.TrimEnd();

            if (trimmed.TrimStart().StartsWith("```", StringComparison.Ordinal))
            {
                FlushList();
                if (!inCode)
                {
                    inCode = true;
                    codeLines.Clear();
                }
                else
                {
                    inCode = false;
                    var pre = new Paragraph(new Run(string.Join("\n", codeLines)))
                    {
                        FontFamily = new FontFamily("Cascadia Code, Consolas, monospace"),
                        FontSize = 12,
                        Background = new SolidColorBrush(codeBg),
                        Padding = new Thickness(10, 8, 10, 8),
                        Margin = new Thickness(0, 4, 0, 8)
                    };
                    doc.Blocks.Add(pre);
                }
                continue;
            }

            if (inCode)
            {
                codeLines.Add(rawLine);
                continue;
            }

            if (string.IsNullOrWhiteSpace(trimmed))
            {
                FlushList();
                continue;
            }

            if (trimmed.StartsWith("### ", StringComparison.Ordinal))
            {
                FlushList();
                var p = CreateInlineParagraph(trimmed[4..], accent, codeBg);
                p.FontSize = 14.5;
                p.FontWeight = FontWeights.SemiBold;
                p.Margin = new Thickness(0, 10, 0, 4);
                doc.Blocks.Add(p);
                continue;
            }

            if (trimmed.StartsWith("## ", StringComparison.Ordinal))
            {
                FlushList();
                var p = CreateInlineParagraph(trimmed[3..], accent, codeBg);
                p.FontSize = 16;
                p.FontWeight = FontWeights.SemiBold;
                p.Margin = new Thickness(0, 12, 0, 4);
                doc.Blocks.Add(p);
                continue;
            }

            if (trimmed.StartsWith("# ", StringComparison.Ordinal))
            {
                FlushList();
                var p = CreateInlineParagraph(trimmed[2..], fg, codeBg);
                p.FontSize = 18.5;
                p.FontWeight = FontWeights.Bold;
                p.Margin = new Thickness(0, 8, 0, 6);
                doc.Blocks.Add(p);
                continue;
            }

            if (trimmed.StartsWith("> ", StringComparison.Ordinal))
            {
                FlushList();
                var p = CreateInlineParagraph(trimmed[2..], muted, codeBg);
                p.BorderBrush = new SolidColorBrush(accent);
                p.BorderThickness = new Thickness(3, 0, 0, 0);
                p.Padding = new Thickness(10, 2, 4, 2);
                p.Margin = new Thickness(0, 4, 0, 6);
                doc.Blocks.Add(p);
                continue;
            }

            var listCheck = trimmed.TrimStart();
            if (listCheck.StartsWith("- ", StringComparison.Ordinal) ||
                listCheck.StartsWith("* ", StringComparison.Ordinal) ||
                listCheck.StartsWith("· ", StringComparison.Ordinal))
            {
                currentList ??= new List
                {
                    MarkerStyle = TextMarkerStyle.Disc,
                    Margin = new Thickness(14, 2, 0, 6)
                };
                var itemText = listCheck[2..];
                var itemPara = CreateInlineParagraph(itemText, fg, codeBg);
                itemPara.Margin = new Thickness(0, 1, 0, 2);
                currentList.ListItems.Add(new ListItem(itemPara));
                continue;
            }

            FlushList();
            var normal = CreateInlineParagraph(trimmed, fg, codeBg);
            normal.Margin = new Thickness(0, 2, 0, 6);
            doc.Blocks.Add(normal);
        }

        FlushList();
        if (inCode && codeLines.Count > 0)
        {
            doc.Blocks.Add(new Paragraph(new Run(string.Join("\n", codeLines)))
            {
                FontFamily = new FontFamily("Cascadia Code, Consolas, monospace"),
                FontSize = 12,
                Background = new SolidColorBrush(codeBg),
                Padding = new Thickness(10, 8, 10, 8)
            });
        }

        return doc;
    }

    private static Paragraph CreateInlineParagraph(string text, Color defaultColor, Color codeBg)
    {
        var p = new Paragraph { Foreground = new SolidColorBrush(defaultColor) };
        var pos = 0;
        foreach (Match m in InlineTokenRegex().Matches(text))
        {
            if (m.Index > pos)
            {
                p.Inlines.Add(new Run(text[pos..m.Index]));
            }

            var tok = m.Value;
            if (tok.StartsWith('`') && tok.EndsWith('`') && tok.Length >= 2)
            {
                p.Inlines.Add(new Run($" {tok[1..^1]} ")
                {
                    FontFamily = new FontFamily("Cascadia Code, Consolas, monospace"),
                    FontSize = 12,
                    Background = new SolidColorBrush(codeBg)
                });
            }
            else if (tok.StartsWith("**", StringComparison.Ordinal) && tok.EndsWith("**", StringComparison.Ordinal) && tok.Length >= 4)
            {
                p.Inlines.Add(new Run(tok[2..^2]) { FontWeight = FontWeights.Bold });
            }
            else
            {
                p.Inlines.Add(new Run(tok));
            }

            pos = m.Index + m.Length;
        }

        if (pos < text.Length)
        {
            p.Inlines.Add(new Run(text[pos..]));
        }

        return p;
    }

    public static void SetMarkdown(this RichTextBox rtb, string? markdown, bool isDark = true)
    {
        rtb.Document = Render(markdown, isDark);
    }
}
